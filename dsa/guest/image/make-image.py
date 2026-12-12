"""Makes a DSA guest image from the published AOSP build inputs of one Android version.

    uv run dsa/guest/image/make-image.py --major 17 --keys .scratch/image-keys

It takes the pinned target_files, otatools and dexpreopt_tools (fetch.sh downloads them) and:

1. removes the launcher, SystemUI and the keyboard app, because the host is the shell, and
   the apps a desktop subsystem has no use for (UNNEEDED_APPS);
2. switches the build to user (not debuggable), with adbd stopped until the user turns
   developer mode on (ADB_PROPS);
3. drops the published kernel modules (they belong to Google's kernel, and DSA ships its
   own kernel with the drivers built in) and installs the Hyper-V mount table;
   with --channeld and --agent, it adds the control channel daemon and the agent, the
   platform app that reports each app task to the host; with --default-apps, it adds the
   default apps dsa/apps builds (a clock, a gallery, a camera, a music player, a calculator, a
   recorder and the file manager) in place of the AOSP apps they replace;
4. re-signs every APK, APEX and verified boot image with the keys in --keys, because the
   published build is signed with AOSP's test keys, whose private halves are public;
5. compiles the system apps users open (COMPILED_APPS) with the build's own dex2oat
   (dexpreopt_tools.zip), against the guest's boot image, so they do not run interpreted, and
   compiles again, with its own filter, any app the published build shipped compiled whose
   dex no longer matches its odex (PREBUILT_OAT_RECORD), and services.jar, whose window
   manager it edits so a freeform window gets its status bar inset (SERVICES_INSETS_CODE),
   whose package manager it edits so an app with arm64-v8a code
   only installs while ARM translation is on (SERVICES_ABI_CODE), and whose WebView service it
   edits so the WebView zygote starts with the first renderer (SERVICES_WEBVIEW_ZYGOTE_CODE);
6. builds the images from those contents (the ones signing built before anything was compiled
   are dropped), checks that they hold the boot images, odex and boot class path jars it made
   (built_image_problems), and lays them out on the template of a user's Android disk.

The results go to dsa/target/image/<version>/:

- system.vhdx: the read-only system disk every user's VM shares (dynamic, so it holds only
  what is written): the super partition with Android itself and its verified boot data
  (the vbmeta images, and the boot images verified boot checks: boot, init_boot,
  vendor_boot);
- data.vhdx: the template of a user's data disk: empty misc, metadata and userdata
  partitions, which Android writes and formats on first boot;
- initrd.img: the vendor and generic ramdisks, which the VM boots with DSA's kernel;
- image.json: the version, the kernel command line the VM needs, and the files' SHA-256;
- image.json.sig: image.json's signature by the verified boot key, which the host checks with
  DSA's AVB public key before every boot (sign-image.sh);
- arm-translation.zip, with --arm-translation (x86_64 only): the default ARM translation
  package released beside the image, which image.json describes under "arm_translation". The
  system partition carries the same package's system image, which Android uses from its first
  start while the user has installed no package of their own.

With --framework, the system partition carries the patched SurfaceFlinger, libhwui and libEGL
that recover from a GPU device loss, and libandroid_runtime, which gives Google Play the
computer's memory, in place of the build's own (FRAMEWORK_FILES), and
image.json describes them under "framework". When the framework build has DSA's KeyMint
(KEYMINT_FILES), whose root key of key blobs comes from the host, the vendor partition carries it
in place of the KeyMint APEX, which the image then does not select. When it has services.jar
(FRAMEWORK_JAVA_FILES), built from source with the window manager that gives a dialog no caption
bar inset, the system partition carries that jar in place of the build's own, which is then not
dex edited: the patches it is built with make the same changes. framework.jar comes with it,
built with the change that rebuilds the views of a task set to forced system scaling at its new
density; it is on the boot class path, so the image compiles the boot images again for it, and
every odex compiled against them (rebuild_boot_images).
"""

import argparse
import base64
import gzip
import hashlib
import importlib.util
import io
import json
import math
import os
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
import zipfile
import zlib
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]

# The host is the shell: no launcher, no SystemUI, no keyboard app in the guest.
SHELL_APPS = ["Launcher3QuickStep", "SystemUI", "LatinIME"]

# Apps a desktop subsystem has no use for, removed so they neither take disk nor start and
# hold memory (several start at boot or on every connectivity or locale change). Each is
# a leaf: no other app, provider or system service needs it, and an app that sends one of
# their intents gets the usual "no app can do this" answer. Removed only when the build has
# them; make-image prints each one it removes.
#
# Kept on purpose, because apps rely on them: WebView, every content provider (contacts,
# calendar, media, downloads, settings, telephony's database), PackageInstaller,
# PermissionController, DocumentsUI, the print spooler, the sound picker, Settings, Provision
# (it marks the device set up), Telecom (system_server binds it at boot, and calling apps place
# their own calls through it), CarrierConfig and the browser. The clock, the camera, the
# calculator and DocumentsUI give way to the default apps (DEFAULT_APPS_SOURCE), which take
# their package names. The browser
# stays although web links go to the host's browser by default (the agent holds the browser
# role then): an app may start it by name, the user can choose to keep links in Android, which
# gives the role back to it, and a link that cannot reach the host opens in it.
UNNEEDED_APPS = [
    # Telephony without a modem (the radio HAL is removed): calls, SMS, the SIM toolkit, MMS,
    # emergency information, IMS entitlement and the carrier's captive portal app.
    "Dialer",
    "messaging",
    "Stk",
    "MmsService",
    "EmergencyInfo",
    "ImsServiceEntitlement",
    "CarrierDefaultApp",
    # TeleService, the com.android.phone process: persistent, so the activity manager starts it
    # at boot and again whenever it ends, and it held about 8.5 MiB. Without the telephony
    # feature (unavailable-features.xml) it sets nothing up (PhoneGlobals returns at once), so
    # it publishes none of the phone, subscription or carrier config services and system_server
    # already runs without them, as an Android TV build, which has no TeleService, does.
    # Telecom stays for apps that place their own calls. The telephony provider, which runs
    # under the same name, stays and starts only when an app asks it something.
    "TeleService",
    # The opportunistic network service (com.android.ons) chooses between the SIMs of a
    # modem, which this VM does not have. It goes with TeleService: it shares the phone's
    # user ID and process, is persistent and starts at boot, and the network permissions it
    # uses are declared only by TeleService. Left alone it crashes on its first network
    # callback, the activity manager restarts it at once, and after a few crashes the rescue
    # party reboots Android within a minute of every boot.
    "ONS",
    # Screen savers and wallpapers: the host draws the desktop, and the guest's display is
    # never seen, so there is no screen to save or wallpaper to show (SystemUI, which draws
    # it, is removed above).
    "BasicDreams",
    "PhotoTable",
    "LiveWallpapersPicker",
    "WallpaperPicker",
    # The secure element service is a persistent process, and no secure element exists here.
    "SecureElement",
    # The search widget lives on the launcher, which is removed.
    "QuickSearchBox",
    # Cuttlefish's monitoring service (com.android.google.gce.gceservice) reports boot and
    # network state to the Cuttlefish launcher on its host, which DSA does not have.
    "CuttlefishService",
    # Old AOSP user apps whose upstream maintenance has effectively stopped. The image's
    # default apps (DEFAULT_APPS_SOURCE) bring a gallery and a music player under these apps'
    # package names; no calendar is shipped, so the user installs the one they want. The providers and services beside
    # them (CalendarProvider, MediaProvider, DownloadProvider, MusicFX) stay, so other apps
    # that read calendars, media or downloads keep working.
    "Calendar",
    "Gallery2",
    "Music",
    # A text-to-speech engine of the guest's own, when a build has one: the agent's engine
    # speaks with the host's voices and is the default, and an engine here would hold its
    # voices in the guest's memory.
    "PicoTts",
]

REMOVED_APPS = SHELL_APPS + UNNEEDED_APPS

# Vendor HALs whose devices a Hyper-V VM does not have: oemlock, UWB and Bluetooth talk to
# the host over Cuttlefish's virtio consoles, and Thread needs a radio. They abort in a loop,
# and system_server waits for the oemlock HAL, which their APEXes declare, forever. Cuttlefish's
# Bluetooth HAL reaches a controller emulator on Cuttlefish's host; DSA's (BLUETOOTH_FILES)
# takes its place and reaches the host's Bluetooth.
# NFC and the radio interface layer reach Cuttlefish's NFC and modem simulators the same way.
REMOVED_APEXES = [
    "com.google.cf.oemlock",
    "com.android.hardware.uwb",
    "com.google.cf.bt",
    "com.android.hardware.threadnetwork",
    "com.google.cf.nfc",
    "com.google.cf.rild",
] + [
    # Cuttlefish's example HALs for devices a desktop VM does not have. Each ran as a process
    # of its own from boot (about 1 MiB of PSS, plus its page tables, kernel stacks and binder
    # threads in the guest's kernel) and answered with fixed values or nothing. Each is
    # optional to the framework, which runs without it as a device without that hardware does:
    # - authsecret and rebootescrow: secrets for a secure element and for resuming an update
    #   after a reboot; the user's credential and the host's image updates do without them.
    # - cas: conditional access for broadcast television tuners.
    # - contexthub: a phone's sensor hub; its feature goes too (unavailable-features.xml).
    # - input.processor: a model that classifies touch input; input then goes unclassified,
    #   as on every device without one.
    # - ir (com.google.cf.ir): an infrared blaster; its feature goes too, because the
    #   consumer IR service refuses to start with the feature but no HAL.
    # - memtrack: per-process GPU memory for dumpsys; the example reported none anyway.
    # - net.nlinterceptor and tetheroffload: a modem's netlink filter and tethering offloaded
    #   to a modem.
    # - neuralnetworks: three sample NNAPI drivers on the CPU; the NNAPI runtime falls back to
    #   its own CPU path, which they only imitated.
    # - secure_element: the HAL behind the SecureElement app, which is removed above.
    # - usb: a phone's USB-C port roles; USB devices the host lends need no port HAL.
    # - vibrator: a phone's vibration motor; Android then reports no vibrator.
    "com.android.hardware.authsecret",
    "com.android.hardware.rebootescrow",
    "com.android.hardware.cas",
    "com.android.hardware.contexthub",
    "com.android.hardware.input.processor",
    "com.google.cf.ir",
    "com.android.hardware.memtrack",
    "com.android.hardware.net.nlinterceptor",
    "com.android.hardware.tetheroffload",
    "com.android.hardware.neuralnetworks",
    "com.android.hardware.secure_element",
    "com.android.hardware.usb",
    "com.android.hardware.vibrator",
]

# The virtual face and fingerprint HALs, installed as plain vendor files. They fake a sensor
# no PC has, so Settings offered face and fingerprint unlock that nothing could complete,
# and system_server started both HALs for it. With them go the features that make
# system_server start the biometric services (unavailable-features.xml as well, in case
# another permissions file declares them).
REMOVED_VENDOR_FILES = [
    "VENDOR/bin/hw/android.hardware.biometrics.face-service.default",
    "VENDOR/bin/hw/android.hardware.biometrics.fingerprint-service.default",
    "VENDOR/etc/init/face-default.rc",
    "VENDOR/etc/init/fingerprint-default.rc",
    "VENDOR/etc/vintf/manifest/face-default.xml",
    "VENDOR/etc/vintf/manifest/fingerprint-default.xml",
    "VENDOR/etc/permissions/android.hardware.biometrics.face.xml",
    "VENDOR/etc/permissions/android.hardware.fingerprint.xml",
]

# Settings controllers that crash without the Bluetooth service. With the Bluetooth features
# withdrawn, system_server does not start it, so SettingsLib's LocalBluetoothManager is null,
# and LocalMediaManager is left without the InfoMediaManager it calls into. These two call it
# as soon as the sound screen opens (MediaOutputPreferenceController.onStart, and
# RemoteVolumeGroupController's constructor), which takes down the Settings process and its
# window. The preferences they drive pick a media output and set a cast session's volume,
# neither of which the guest has without Bluetooth. They are removed from the compiled screen
# in Settings.apk, which is signed again with the rest. Bluetooth comes back as a host HAL,
# and these go back in with it.
SETTINGS_APK = "/priv-app/Settings/Settings.apk"
SETTINGS_CONTROLLERS_WITHOUT_BLUETOOTH = {
    "res/xml/sound_settings.xml": [
        "com.android.settings.sound.MediaOutputPreferenceController",
        "com.android.settings.notification.RemoteVolumeGroupController",
    ],
    # The hearing devices entry. Its controller asks the null LocalBluetoothManager for its
    # profile manager in its constructor, and the page behind it lists and pairs Bluetooth
    # hearing aids.
    "res/xml/accessibility_settings.xml": [
        "com.android.settings.accessibility.AccessibilityHearingAidPreferenceController",
    ],
    # The previously connected devices list on Connected devices. It counts as available
    # without Bluetooth, because the dock updater it also drives is always there, and its
    # SavedBluetoothDeviceUpdater asks the null default adapter isEnabled() as soon as the
    # screen is shown. It lists saved Bluetooth devices (and docks, which a VM has none of).
    "res/xml/connected_devices.xml": [
        "com.android.settings.connecteddevice.PreviouslyConnectedDevicePreferenceController",
    ],
    # The page behind that list's "see all", which search still opens: its saved devices
    # list counts as available for the same dock reason and calls the same forceUpdate.
    "res/xml/previously_connected_devices.xml": [
        "com.android.settings.connecteddevice.SavedDeviceGroupController",
    ],
    # The hearing devices page, which search and the accessibility shortcut still open with
    # its entry gone: the available hearing devices list registers with the null
    # LocalBluetoothManager's event manager in onStart, which runs while it is unavailable.
    "res/xml/accessibility_hearing_aids.xml": [
        "com.android.settings.accessibility.AvailableHearingDevicePreferenceController",
    ],
}

# Settings code that dereferences the missing Bluetooth adapter where no preference can be
# taken out instead, edited in the dex files of Settings.apk. Each edit keeps the size of the
# method, so nothing else in the dex file moves.
#
# BluetoothUtils.isAudioSharingSupported (SettingsLib) calls isLeAudioBroadcastSourceSupported
# on BluetoothAdapter.getDefaultAdapter(), which is null here. The connected devices screen
# asks it in its fragment's onAttach, and so do the audio sharing and media device controllers
# on it, so the screen took the Settings process down each time it opened. LE audio sharing is
# a Bluetooth feature, so "not supported" is the true answer: the method returns false.
#
# AccessibilitySettings.onAttach hands the fragment manager to the hearing aid controller.
# That controller cannot be made without Bluetooth (above), so the fragment's lookup returns
# null and the call threw. The call is skipped; nothing else uses its result.
#
# ConnectedDeviceDashboardFragment, PreviouslyConnectedDeviceDashboardFragment and
# AccessibilityHearingAidsFragment hand themselves, in onAttach, to the controllers taken out
# of their screens above, which their use() lookups no longer find: those init calls are
# skipped too.
#
# Bluetooth comes back as a host HAL, and these edits go with it.
SETTINGS_CODE_WITHOUT_BLUETOOTH = {
    "Lcom/android/settingslib/bluetooth/BluetoothUtils;->isAudioSharingSupported": ("return false", None),
    "Lcom/android/settings/accessibility/AccessibilitySettings;->onAttach": (
        "skip call",
        "Lcom/android/settings/accessibility/AccessibilityHearingAidPreferenceController;->setFragmentManager",
    ),
    "Lcom/android/settings/connecteddevice/ConnectedDeviceDashboardFragment;->onAttach": [
        ("skip call", "Lcom/android/settings/connecteddevice/PreviouslyConnectedDevicePreferenceController;->init"),
    ],
    "Lcom/android/settings/connecteddevice/PreviouslyConnectedDeviceDashboardFragment;->onAttach": [
        ("skip call", "Lcom/android/settings/connecteddevice/SavedDeviceGroupController;->init"),
    ],
    "Lcom/android/settings/accessibility/AccessibilityHearingAidsFragment;->onAttach": [
        ("skip call", "Lcom/android/settings/accessibility/AvailableHearingDevicePreferenceController;->init"),
    ],
}

# Settings code that asks an app the image leaves out (REMOVED_APPS), and takes the Settings
# process and its window down when that app is not there.
#
# EmergencyInfo holds the emergency SOS gesture's state behind its content provider
# (com.android.emergency.gesture). SettingsLib's EmergencyNumberUtils asks it with
# ContentResolver.call, which throws IllegalArgumentException("Unknown authority") when no
# package has the provider: the Safety & emergency page asked for the gesture's summary each
# time it opened and Settings ended. The page's entry is hidden by the Settings overlay
# (SETTINGS_OVERLAY_BOOLEANS). These edits answer for the code behind it, which that entry's
# page still runs when something opens it by name: a guest with no telephony has no emergency
# call to place, so the gesture and its sound are off, the true answer, and the page watches
# no provider (registering an observer on an authority no package has throws
# SecurityException for an app that targets Android 8 or later).
#
# SystemUI draws the brightness slider (Intent.ACTION_SHOW_BRIGHTNESS_DIALOG, sent to
# com.android.systemui by name). Display's "Brightness level" row starts it without asking
# whether anything answers, so a click threw ActivityNotFoundException. The Display page no
# longer has the row (SETTINGS_PREFERENCES_WITHOUT_BRIGHTNESS); these edits keep the code
# behind it from starting the slider should anything else still reach it.
SETTINGS_BRIGHTNESS_DIALOG_STARTS = [
    ("skip call", "Landroid/content/Context;->startActivityForResult"),
    ("skip call", "Landroid/content/Context;->startActivityAsUser"),
]
SETTINGS_CODE_WITHOUT_REMOVED_APPS = {
    "Lcom/android/settingslib/emergencynumber/EmergencyNumberUtils;->getEmergencyGestureEnabled": (
        "return false", None),
    "Lcom/android/settingslib/emergencynumber/EmergencyNumberUtils;->getEmergencyGestureSoundEnabled": (
        "return false", None),
    "Lcom/android/settings/emergency/EmergencyGestureNumberOverridePreferenceController;->onStart": [
        ("skip call", "Landroid/content/ContentResolver;->registerContentObserver"),
    ],
    "Lcom/android/settings/display/BrightnessLevelPreferenceController;->handlePreferenceTreeClick":
        SETTINGS_BRIGHTNESS_DIALOG_STARTS,
    "Lcom/android/settings/display/BrightnessLevelPreference;->onPreferenceClick": SETTINGS_BRIGHTNESS_DIALOG_STARTS,
    "Lcom/android/settings/BrightnessPreference;->onClick": SETTINGS_BRIGHTNESS_DIALOG_STARTS,
}
# The Display page's Brightness category, taken out of the compiled page with everything in
# it: "Brightness level", "Adaptive brightness" and "HDR brightness". On a PC the host owns the
# monitor's brightness. The guest's display reports no brightness control to Android and
# passes no level to the host, so the level row changed nothing a user could see, and
# adaptive brightness only sets that same level from the light sensor (the framework overlay
# also says the device has no adaptive brightness: FRAMEWORK_OVERLAY_BOOLEANS). HDR brightness
# is shown only for an HDR display, which a task's display is not.
#
# The whole category goes, not each row by its availability: a category keeps its title
# whether or not any row in it is shown, so the page would show "Brightness" over nothing.
# Android 16's and 17's Display page is "hybrid": Settings inflates this XML and binds the
# code-built rows of DisplayScreen (BrightnessLevelPreference, and on Android 17
# AutoBrightnessScreen) only onto the preferences the XML has, so those go with it. The
# controllers the category names in the XML are not made, and BrightnessLevelPreferenceController,
# which DisplaySettings makes in code, finds no row to show.
SETTINGS_PREFERENCES_WITHOUT_BRIGHTNESS = {"res/xml/display_settings.xml": ["category_brightness"]}
# Android 17's Settings home page (TopLevelSettings.setPaddingHorizontal) pads its list's
# bottom by dashboard_padding_bottom (16 dp) when isRunningInFreeformWindow, which asks
# whether the window shows a caption bar. That padding stands in for the navigation bar inset
# Android's own desktop windows lack, so the last card does not sit on the window's bottom
# edge. A DSA window has no navigation bar inset either, so Settings keeps that padding as
# Android's desktop windows show it: nothing below edits the method.
SETTINGS_FREEFORM_WINDOW = "Lcom/android/settings/homepage/TopLevelSettings;->isRunningInFreeformWindow"

# The room every other Settings page keeps below its last row: the home page's, the value of
# Android 17's dashboard_padding_bottom. Settings gives only its home list that padding. A
# page opened from it takes the space below its list from the navigation bar inset alone
# (Utils.setupEdgeToEdge pads the page's content by it, and a Compose page's scaffold hands it
# to the page as its bottom padding). A task has no such inset, so the last card of every sub
# page ended on the window's bottom edge, its rounded corners touching it, while the home page
# did not. Each kind of page gets the home page's room at the end of what it scrolls, inside
# the list, so rows still scroll to the window's edge and only the end of the list stops
# short of it (SETTINGS_LIST_END for the pages laid out in XML, SETTINGS_CODE_LIST_END for
# the others).
SETTINGS_LIST_END_DP = 16
_SPA = "Lcom/android/settingslib/spa"
_COMPOSE_BOTTOM_PADDING = "Landroidx/compose/foundation/layout/PaddingValues;->calculateBottomPadding-D9Ej5fM"
# - Settings' Compose pages (the app lists, an app's page, the special access pages) are laid
#   out by two scaffolds of SettingsLib, which give a page the bottom of the window insets as
#   the padding below what it scrolls: SettingsScaffold through VerticalPaddingValues (a
#   spacer at the end of RegularScaffold's column), SearchScaffold straight from Material's
#   Scaffold (the content padding of the app list). Both read it with
#   PaddingValues.calculateBottomPadding, and both get the room instead: a task has no inset
#   along its bottom edge of any kind (no navigation bar, no input method window, no cutout),
#   so the room replaces a 0, and the methods have no code units to spare for a sum. The
#   compiler names SearchScaffold's lambda as it likes, so every method of its class that
#   reads the padding is edited.
# - Android 16's home page (TopLevelSettings.onCreateRecyclerView) calls
#   setPadding(mPaddingHorizontal, 0, mPaddingHorizontal, 0) on its list, and that build has
#   no freeform padding of its own. Nothing in it sets mPaddingHorizontal, so the call only
#   drops the padding the list's layout now has (SETTINGS_LIST_END): it is skipped, and the
#   home list keeps the same room as on Android 17, whose method makes no such call.
SETTINGS_CODE_LIST_END = {
    f"{_SPA}/framework/compose/VerticalPaddingValues;->calculateBottomPadding-D9Ej5fM": (
        "constant result", {"call": _COMPOSE_BOTTOM_PADDING, "float": float(SETTINGS_LIST_END_DP)}),
    f"{_SPA}/widget/scaffold/SearchScaffoldKt;->*": (
        "constant result", {"call": _COMPOSE_BOTTOM_PADDING, "float": float(SETTINGS_LIST_END_DP)}),
    "Lcom/android/settings/homepage/TopLevelSettings;->onCreateRecyclerView": [
        ("skip call", "Landroid/view/ViewGroup;->setPadding"),
    ],
}
# Every edit of Settings' code.
SETTINGS_CODE = {**SETTINGS_CODE_WITHOUT_BLUETOOTH, **SETTINGS_CODE_WITHOUT_REMOVED_APPS, **SETTINGS_CODE_LIST_END}

# PermissionController lives in the permission APEX, which is unpacked, edited and packed
# again before signing (see edit_permission_apex).
PERMISSION_CONTROLLER_APK = "PermissionController.apk"
PERMISSION_APEXES = ["SYSTEM/apex/com.android.permission.apex", "SYSTEM/apex/com.android.permission.capex"]

# The host window's title bar is Android's status bar. A task's window draws its caption over
# the task's top band, and the agent gives the task status bar and caption bar inset sources
# as high as that band. An app that draws edge to edge then lays out below the band as it lays
# out below a phone's status bar, and draws its own status bar background under the caption;
# an app that does not gets the status bar background Android draws for it there. Along the
# task's bottom edge the agent gives nothing: the host has no navigation bar, and a band as
# high as a gesture navigation phone's stays empty in a window, where the phone shows its
# gesture handle. An app's bottom bar sits on the window's bottom edge, as the app lays it
# out without a navigation bar.
#
# Android hands a window in a floating windowing mode (freeform, as every DSA task is, or
# picture-in-picture) only its caption bar and IME insets: InsetsPolicy's
# enforceInsetsPolicyForTarget keeps WindowInsets.Type.captionBar() (and the IME) and drops
# the rest. The status bar source the agent gives the task never reached its app, so an app
# that pads its toolbar by its status bar inset, as most edge-to-edge apps do (FLO's player
# screen, for one), got 0 and drew its toolbar under the caption, its buttons under the
# window's close button. The call that names the kept types names systemBars() instead
# (status bars, navigation bars and the caption bar), so the app receives the status bar
# source too, and with it the inset a phone gives it. The guest has no navigation bar and no
# system UI of its own, so the only system bar sources are the ones the agent gives tasks,
# none of them along a task's bottom edge. Only the first call after isFloating changes: Android 16 and 17 have no other caption bar call before it, and a
# later Android that tests a source's type against captionBar() before it keeps that test.
#
# services.jar is compiled ahead of time (services.odex, .vdex and .art beside it), for its
# dex: the edited jar is compiled again with the published build's filter, class loader
# context and profile (SERVICES_PROFILE), as compile_apps compiles an edited app.
#
# These edits, and SERVICES_ABI_CODE's and SERVICES_WEBVIEW_ZYGOTE_CODE's below, are made to the
# published build's jar only. With --framework from a build that has services.jar
# (FRAMEWORK_JAVA_FILES), the image takes that jar instead: frameworks/base's patches in
# dsa/guest/framework make the same changes in the source, and one a dex edit cannot make (no
# caption bar source for a window that does not cover the task's caption band, so a dialog is
# drawn where it takes its taps). check-image.py checks either jar for the changes these edits
# describe.
SERVICES_JAR = "SYSTEM/framework/services.jar"
SERVICES_INSETS_CODE = {
    "Lcom/android/server/wm/InsetsPolicy;->enforceInsetsPolicyForTarget": ("replace call", {
        "after": "Landroid/app/WindowConfiguration;->isFloating",
        "old": "Landroid/view/WindowInsets$Type;->captionBar",
        "new": "Landroid/view/WindowInsets$Type;->systemBars",
    }),
}

# An app whose native code is for arm64-v8a only installs while ARM translation is on, whatever
# its manifest says. PackageAbiHelperImpl.derivePackageAbi chooses the ABI of a multiArch app
# (android:multiArch="true") that targets Android 15 or later, installed without an ABI
# override, from the "natively supported" 64-bit ABIs only: Build.SUPPORTED_64_BIT_ABIS
# without each ABI a native bridge translates (ro.dalvik.vm.isa.<isa> set). Its libraries
# must cover one of those, or Android refuses the app with
# INSTALL_FAILED_MULTI_ARCH_NOT_MATCH_ALL_NATIVE_ABIS ("The multiArch app's native libs don't
# support all the natively supported ABIs of the device"). With translation on, the guest's
# 64-bit ABIs are x86_64 and arm64-v8a (arm-translation-on.prop), arm64-v8a through the bridge,
# so that list was x86_64 alone, and Google Play's arm64-v8a-only multiArch apps were refused
# although the translator runs them, as it runs every other arm64-v8a app.
#
# getNativelySupported64BitAbis returns Build.SUPPORTED_64_BIT_ABIS instead, in its order:
# x86_64 first, then arm64-v8a while translation is on. Android takes the first of them the
# app's libraries have, so an app with x86_64 code is installed as x86_64 as before, and one
# with arm64-v8a code only is installed as arm64-v8a and runs through the translator. With
# translation off the list is x86_64 alone (arm-translation-off.prop), so nothing changes:
# Android refuses an arm64-v8a-only app, and the host says why before it reaches Android (the
# translation-off refusal). The guest is 64-bit only: Build.SUPPORTED_32_BIT_ABIS is empty and
# the 32-bit list is left as it is, so an app with only 32-bit code is still refused.
_ABI_HELPER = "Lcom/android/server/pm/PackageAbiHelperImpl;"
SERVICES_ABI_CODE = {
    f"{_ABI_HELPER}->getNativelySupported64BitAbis": ("replace code", {
        # As d8 compiles Android 16's and 17's: the cached list, or the list derived from
        # Build.SUPPORTED_64_BIT_ABIS and cached.
        "old": [
            f"sget-object v0, {_ABI_HELPER}->sNativelySupported64BitAbis",
            "if-eqz v0, :derive",
            "return-object v0",
            ":derive",
            "sget-object v0, Landroid/os/Build;->SUPPORTED_64_BIT_ABIS",
            f"invoke-static {{v0}}, {_ABI_HELPER}->getNativelySupportedAbis",
            "move-result-object v0",
            f"sput-object v0, {_ABI_HELPER}->sNativelySupported64BitAbis",
            "return-object v0",
        ],
        "registers": 1,
        "new": [
            "sget-object v0, Landroid/os/Build;->SUPPORTED_64_BIT_ABIS",
            "return-object v0",
        ],
    }),
}
# The WebView zygote starts the first time an app needs a WebView renderer, not at boot.
# WebViewUpdateService started it on a background thread as soon as WebView's RELRO files were
# made (SystemImpl.ensureZygoteStarted, which only calls WebViewZygote.getProcess), so a boot
# with no app that shows web content still held the zygote, 5 to 7 MiB of PSS, for the whole
# session. The call is skipped; WebViewZygote.getProcess, which the activity manager calls to
# start each renderer (Process.startWebView), starts the zygote when there is none and keeps
# it from then on, as before. The first WebView of a boot then waits for the zygote's start
# and its preload of WebView, a few hundred milliseconds once; every later one is as quick as
# before. A provider change stops and restarts the zygote the same way. R8 may have inlined
# ensureZygoteStarted into its caller, so the call is skipped there too; check-image refuses a
# services.jar that still calls getProcess from anywhere.
WEBVIEW_ZYGOTE_START = "Landroid/webkit/WebViewZygote;->getProcess"
SERVICES_WEBVIEW_ZYGOTE_CODE = {
    "Lcom/android/server/webkit/SystemImpl;->ensureZygoteStarted": ("skip call", WEBVIEW_ZYGOTE_START),
    "Lcom/android/server/webkit/WebViewUpdateServiceImpl2;->startZygoteWhenReady": (
        "skip call", WEBVIEW_ZYGOTE_START),
}
SERVICES_CODE = {**SERVICES_INSETS_CODE, **SERVICES_ABI_CODE, **SERVICES_WEBVIEW_ZYGOTE_CODE}
# The jars whose dex make-image.py edits, compiled again after the edit like EDITED_APPS.
EDITED_JARS = [SERVICES_JAR]
# The profile services.jar was compiled with: frameworks/base's services/art-profile and
# art-profile-extra, one after the other (the build's art-profile-combined), at the commit the
# published build was made from. inputs.json names them for each build (services_profile and
# services_profile_extra), and fetch.sh downloads them beside the build's other inputs.
# profman turns them into the binary profile dex2oat reads; should it fail, services.jar is
# compiled with speed, which compiles all of what speed-profile compiles.
SERVICES_PROFILE_INPUT = "services_profile"

# Cuttlefish's logger writes to a virtio console Hyper-V does not have, so it exits as soon as
# it starts. init starts it again every five seconds, and each exit runs flags_health_check.
# Nothing takes its place: Android's log stays in logd's memory, and the control daemon sends
# it to the host only while someone reads it (`dsa logcat`).
REMOVED_INIT_SCRIPTS = ["VENDOR/etc/init/seriallogging.rc"]

# update_engine, the A/B update daemon: the host updates Android by replacing the whole image
# (its image store downloads, checks and trial-boots each one), and the system disk is read
# only, so the daemon never has an update to apply. It started at every boot and stayed, about
# 3.5 MiB for the guest's whole life. Its init script goes with it, so init never starts it.
REMOVED_SYSTEM_FILES = ["SYSTEM/etc/init/update_engine.rc", "SYSTEM/bin/update_engine"]

# The user's disk. The super partition's UUID is how first-stage init finds the disk, so it
# is fixed and passed on the kernel command line.
SUPER_UUID = "6b1ad5ad-0d5a-4dd3-9a6b-5a0a1d5a5a17"
MISC_UUID = "811d3bbb-a7ff-437a-857f-f54af996b190"
# The system disk's own GPT GUID. The kernel command line names the system disk by it, not by
# its kernel name (sda, sdb): a disk's kernel name follows the order Hyper-V's SCSI controller
# probes the disks in, which changes when the host attaches another disk.
SYSTEM_DISK_GUID = "d5a0d15c-5157-4e6d-8d5a-0000000005d5"
DISK_SIZE = 64 << 30
SYSTEM_SMALL_PARTITIONS = [
    ("vbmeta_a", 1 << 20),
    ("vbmeta_system_a", 1 << 20),
    ("vbmeta_system_dlkm_a", 1 << 20),
    ("vbmeta_vendor_dlkm_a", 1 << 20),
    # Verified boot reads these: the top-level vbmeta chains to boot and init_boot and
    # holds the hash of vendor_boot, so without them first stage init cannot set up
    # verity and does not mount /system. The VM boots DSA's kernel and initrd, not these.
    # AVB finds the footer at the end of each partition, so these must match
    # the partition sizes used when sign_target_files_apks signs the images.
    ("boot_a", 64 << 20),
    ("init_boot_a", 8 << 20),
    ("vendor_boot_a", 64 << 20),
]
SMALL_PARTITIONS = SYSTEM_SMALL_PARTITIONS

# The user's data disk, the one the VM can write. misc is here and not on the read-only
# system disk because the boot control HAL writes the boot state into it, and aborts when
# it cannot.
DATA_PARTITIONS = [
    ("misc", 1 << 20),
    ("metadata", 64 << 20),
    ("userdata", 0),
]

# What is written to each partition, from the signed build's IMAGES/.
PARTITION_IMAGES = {
    "vbmeta_a": "vbmeta.img",
    "vbmeta_system_a": "vbmeta_system.img",
    "vbmeta_system_dlkm_a": "vbmeta_system_dlkm.img",
    "vbmeta_vendor_dlkm_a": "vbmeta_vendor_dlkm.img",
    "boot_a": "boot.img",
    "init_boot_a": "init_boot.img",
    "vendor_boot_a": "vendor_boot.img",
}

# ro.adb.secure is 1: adbd authenticates every adb client. A user build's adbd follows 0 only on
# an unlocked boot, and the host boots a verified image locked. The guest has no SystemUI to show
# the prompt that authorises an unknown key, so the host gives the guest the user's adb public key
# at each boot, which init writes into adbd's list (dsa-adb.rc). adbd itself stays stopped, and
# reachable only through the host's loopback bridge, until the user turns developer mode on.
USER_PROPS = {
    "ro.debuggable": "0",
    "ro.adb.secure": "1",
    "ro.secure": "1",
    "ro.force.debuggable": "0",
}

# adb: adbd listens on vsock only, on the port the host bridges to its loopback address, and
# never on TCP. The USB configuration does not start it: init starts and stops it as
# dsa-channeld sets ADB_PROPERTY, which follows the user's developer mode setting.
ADB_VSOCK_PORT = 5555
ADB_PROPS = {
    "service.adb.listen_addrs": f"vsock:{ADB_VSOCK_PORT}",
    "persist.sys.usb.config": "none",
}
# Cuttlefish's product properties make adbd listen on TCP port 5555 as well; that goes.
DROPPED_PROPS = {"persist.adb.tcp.port", "service.adb.tcp.port"}

# Shared memory goes through memfd: libcutils falls back to /dev/ashmem unless this is
# set, and DSA's kernel has no ashmem driver (its memfds answer the ashmem ioctls).
#
# The guest swaps to zram (fstab.dsa, dsa-memory.rc): idle apps' memory is kept compressed
# rather than resident, so the host gets more of it back. lmkd decides from memory pressure
# (PSI), and with swap it must also watch how full the swap is: once the swap is 90% of what
# is swappable and free memory is under the low watermark, it kills cached apps instead of
# letting the guest thrash through a full zram. Thrashing past 30% of the time reclaiming
# counts as pressure too, as on Android Go devices, which have the same small-memory,
# zram-backed shape.
#
# swap_free_low_percentage is 0, which turns lmkd's "swap is low" off. In lmkd's
# mp_event_psi (system/memory/lmkd, lmkd.cpp), swap_is_low feeds two kills: LOW_SWAP_AND_THRASHING
# ("swap_is_low && thrashing > thrashing_limit_pct"), which never looks at free memory, and
# LOW_MEM_AND_SWAP ("swap_is_low && wmark < WMARK_HIGH"). The first killed cached apps in a guest
# with 1.4 GiB free whose zram, sized at boot, was full. Every kill that is left needs free memory
# under a watermark (LOW_MEM_AND_SWAP_UTIL, LOW_MEM_AND_THRASHING, LOW_MEM) or the guest stalled
# (PSI critical, direct reclaim and thrashing), so a guest really short still kills: LOW_MEM_AND_SWAP's
# case falls to LOW_MEM_AND_SWAP_UTIL with a full swap, or to LOW_MEM, which kills cached apps
# whenever the high watermark is breached. The second zram device for memory added after boot
# (dsa-memory.rc) keeps the swap from filling while memory is free in the first place.
#
# ART keeps little free space in each process's heap: the heap is 90% full after a
# collection, where a phone keeps it 75% full (60% on Cuttlefish's 4 GiB phone), with between
# 256 KiB and 2 MiB free. 2 MiB is a 512 MiB Android Go phone's most, a quarter of a 1 GiB
# phone's 8; 256 KiB is half the least any phone keeps, which only the smallest heaps (a few
# MiB live) reach. A phone's values are for a device that has nothing else to do with its
# memory; here what a heap keeps free is memory the host does not get back. Between two
# collections the free space fills with new objects and becomes resident, so on average about
# half of it is resident in every process at any time: with live heaps of 10 to 100 MiB, 2 to
# 4 MiB each before, 1 to 2 now. The free space matters most in the processes with the
# largest heaps, which are the ones that stay: system_server (its heap holds the state of
# every service), Google Play services and the app on screen, none of which is in the
# background, where ART would trim it. The cost is a collection two to four times as often in
# those, which ART does concurrently with pauses well under a millisecond, on a desktop's
# processor. The limits on how far a heap may grow (heapgrowthlimit, heapsize) stay as the
# build sets them, so no app, however large, has less memory to work with.
#
# Those processes are also the ones ART counts as in the foreground, where it multiplies the
# free space it keeps after a collection by the foreground heap growth multiplier, plus one it
# adds for its concurrent compacting collectors: 2 + 1 by default. At 1 the factor is 2 (1 + 1),
# up to 4 MiB, which still leaves the app on screen twice the room a background process gets
# between collections, so scrolling and animations, which allocate the most, do not collect
# more often than a background process would. Low-memory Android devices go further, to 1 in
# all.
#
# ro.config.low_ram is not set, whatever it would save: it turns off multi-window, and every
# task here is a freeform window.
MEMORY_PROPS = {
    "sys.use_memfd": "true",
    "ro.lmk.use_psi": "true",
    "ro.lmk.use_minfree_levels": "false",
    "ro.lmk.swap_free_low_percentage": "0",
    "ro.lmk.swap_util_max": "90",
    "ro.lmk.thrashing_limit": "30",
    "dalvik.vm.heaptargetutilization": "0.9",
    "dalvik.vm.heapminfree": "256k",
    "dalvik.vm.heapmaxfree": "2m",
    "dalvik.vm.foreground-heap-growth-multiplier": "1.0",
}

# The classes the zygote loads and initializes before it forks any app, one per line. A class
# it preloads stays in the zygote's memory, shared with every app it forks: worth it for the
# classes many processes use (the UI toolkit, graphics, networking), which each would otherwise
# load into memory of its own, and pure cost for the classes no process here ever uses. These
# are the features a desktop guest has no device or app for: the modem's telephony (the radio
# HAL and TeleService are removed), SIM and eSIM, SMS and MMS, IMS and carrier services, cars,
# TV input, watches and wearables, NFC, the Bluetooth profiles (only the Bluetooth app and the
# few apps that use Bluetooth load them, and the guest's audio stays with the host's), and the
# lock screen's pattern and credential UI (there is no keyguard and no SystemUI). An
# app that does use one loads the class the first time it does, as for any class not
# preloaded, so nothing behaves differently. The telephony and Bluetooth classes apps reach in
# ordinary code (TelephonyManager for the network's country, BluetoothAdapter to ask whether
# there is one) stay preloaded, since nearly every app's libraries touch them.
#
# The OpenGL driver's preload stays too (ro.zygote.disable_gl_preload is not set): ANGLE's
# libraries are loaded once in the zygote and their relocated data shared, where every app
# would otherwise relocate its own copy.
PRELOADED_CLASSES = "SYSTEM/etc/preloaded-classes"
PRELOAD_DROPPED_PREFIXES = (
    # Telephony past what apps reach in ordinary code.
    "android.telephony.ims.",
    "android.telephony.mbms.",
    "android.telephony.euicc.",
    "android.telephony.gba.",
    "android.telephony.satellite.",
    "android.telephony.emergency.",
    "android.telephony.data.",
    "android.telephony.cdma.",
    "android.telephony.gsm.",
    "android.telephony.Sms",
    "android.telephony.Mms",
    "android.telephony.ImsManager",
    "android.provider.Telephony",
    "android.service.carrier.",
    "android.service.euicc.",
    "com.android.ims.",
    "com.android.internal.telephony.cdma.",
    "com.android.internal.telephony.gsm.",
    "com.android.internal.telephony.uicc.",
    "com.android.internal.telephony.euicc.",
    "com.android.internal.telephony.ims",
    "com.android.internal.telephony.satellite.",
    "com.android.internal.telephony.Sms",
    "com.android.internal.telephony.GsmAlphabet",
    # Cars, TV, watches.
    "android.car.",
    "android.media.tv.",
    "android.tv.",
    "android.app.wearable.",
    "android.service.wearable.",
    # NFC, and Bluetooth past the adapter.
    "android.nfc.",
    "android.bluetooth.",
    # The lock screen.
    "com.android.internal.widget.LockPattern",
    "com.android.internal.widget.LockscreenCredential",
    "android.app.trust.",
)
# What stays of those: the classes apps' libraries reach in ordinary code, with their inner
# classes.
PRELOAD_KEPT_CLASSES = (
    "android.bluetooth.BluetoothAdapter",
    "android.bluetooth.BluetoothManager",
    "android.bluetooth.BluetoothDevice",
    "android.bluetooth.BluetoothProfile",
    "android.bluetooth.BluetoothClass",
)


def preload_dropped(class_name):
    """Whether the zygote stops preloading `class_name` (PRELOAD_DROPPED_PREFIXES)."""
    if any(class_name == kept or class_name.startswith(kept + "$") for kept in PRELOAD_KEPT_CLASSES):
        return False
    return class_name.startswith(PRELOAD_DROPPED_PREFIXES)


def edit_preloaded_classes(text):
    """Returns the zygote's preloaded-classes without the classes no process here uses.
    Comments and blank lines stay."""
    kept = [line for line in text.splitlines()
            if not line.strip() or line.lstrip().startswith("#") or not preload_dropped(line.strip())]
    return "".join(line + "\n" for line in kept)


def preload_count(text):
    """How many classes a preloaded-classes list names: its lines but comments and blank ones."""
    return sum(1 for line in text.splitlines() if line.strip() and not line.lstrip().startswith("#"))

# Isolated compilation recompiles the system server's and the boot image's code inside a
# protected VM of Android's own virtualization framework, which needs KVM in the guest. A
# Hyper-V guest has none, so the service system_server starts for it, and the daily job it
# schedules to start composd and the VM manager, could never complete. Without the property,
# system_server does not start the service; on-device compilation by odrefresh, which needs no
# VM, is unchanged.
SERVICE_PROPS = {
    "ro.config.isolated_compilation_enabled": "false",
}

# The density of the freeform display every task window lives on, by default: a 100% monitor's.
# The host replaces it on the kernel command line at each boot with the density of the user's
# main monitor (196 at 150%: Android's desktop dp is 1/117.23 inch and a host pixel at 100%
# 1/96 inch, so the density is 131 times the scale, rounded to an even number), the density a
# task window there asks its task to draw at. The
# hwcomposer reports it (ro.boot.dsa.display_dpi) and SurfaceFlinger takes it from
# ro.sf.lcd_density alone, which dsa-display.rc sets from androidboot.lcd_density. Without
# ro.sf.lcd_density SurfaceFlinger falls back to 213 dpi ("ro.sf.lcd_density must be defined as
# a build property"): every app then started at 213 and the host's density a moment later, a
# density change, which relaunches every activity that does not handle one itself. hello-vulkan
# was destroyed before its first window that way and crashed in its own clean-up. No build.prop
# may set it: init reads them before any script, and the first value of a read-only property
# stays, so a build.prop value would hold every boot at this default.
DISPLAY_DPI = 130

# The OpenGL ES version Android reports to apps and to app stores: 3.2 (0x30002), which ANGLE
# provides on the host GPU's Vulkan for every app. PackageManager reports it as reqGlEsVersion,
# and Google Play hides every app whose manifest asks for a version above it (<uses-feature
# android:glEsVersion>). Cuttlefish leaves it to its launcher, which passes
# androidboot.opengles.version for init_graphics.vendor.rc to copy; DSA does not run that
# launcher, so without this the property stayed empty, reqGlEsVersion was 0, and Play called
# YouTube incompatible and left YouTube and Chrome out of its search.
OPENGLES_VERSION = 0x30002

# Where ANGLE puts GL buffers, through its own feature switches (read from these properties in
# every process, SurfaceFlinger's too). The guest Vulkan driver shares no memory with the host
# here: it reports each cached host-visible type twice, non-coherent first, read back only when
# the app invalidates, and as a coherent twin read back each time the app's work finishes, which
# ANGLE's renderer learns at every frame. ANGLE takes the coherent twin wherever it prefers
# coherence, so:
# - preferDeviceLocalMemoryHostVisible off: on a GPU whose device memory is host visible
#   (integrated, or a virtual GPU with such a heap), a static buffer went to host-visible
#   coherent memory, where the guest keeps a copy of it and reads it back at every frame. Off,
#   it stays in device memory and is uploaded through ANGLE's non-coherent staging, as on a
#   discrete GPU.
# - preferCachedNoncoherentForDynamicStreamBufferUsage on: buffers the device writes and the
#   app reads (DYNAMIC_READ, STREAM_COPY and the like) go to the non-coherent cached type, which
#   ANGLE invalidates before the app reads it, instead of the twin.
# Buffers the app streams to the device (DYNAMIC_DRAW, STREAM_DRAW) and glReadPixels' staging
# still prefer coherence, and ANGLE has no switch for them.
#
# One more switch is not about memory: supportsAndroidNativeFenceSync off. Without a virtio-gpu
# device or a goldfish sync device, the guest Vulkan driver has no way to make a sync fd the
# host signals, so vkGetFenceFdKHR and vkGetSemaphoreFdKHR succeed and give back -1. ANGLE
# offered EGL_ANDROID_native_fence_sync on top of that, and every eglDupNativeFenceFDANDROID
# returned EGL_NO_NATIVE_FENCE_FD_ANDROID with no error: SurfaceFlinger logged "failed to dup
# EGL native fence sync: 0x3000" for each frame it composed itself (thousands an hour), and
# GLConsumer's release fence failed outright. With no fd, RenderEngine waits for the GPU on the
# CPU before handing the frame on, which is what it does without the extension too, so turning
# it off changes nothing but the noise; GLConsumer moves to EGL_KHR_fence_sync. Upstream ANGLE
# turns it off on Lavapipe for the same reason.
ANGLE_MEMORY_PROPS = {
    "debug.angle.feature_overrides_disabled": (
        "preferDeviceLocalMemoryHostVisible:supportsAndroidNativeFenceSync"
    ),
    "debug.angle.feature_overrides_enabled": "preferCachedNoncoherentForDynamicStreamBufferUsage",
}

GRAPHICS_PROPS = {
    "ro.hardware.egl": "angle",
    "ro.hardware.vulkan": "ranchu",
    "ro.hardware.gralloc": "minigbm",
    "ro.cpuvulkan.version": "0",
    "ro.opengles.version": str(OPENGLES_VERSION),
    **ANGLE_MEMORY_PROPS,
}

# Properties no build.prop may set, whatever the input build's files say: the boot sets them.
BOOT_SET_PROPS = {"ro.sf.lcd_density"}

# ro.vulkan.apex makes the Vulkan loader take Cuttlefish's driver from its APEX, which
# reaches the host only through virtio-gpu or the goldfish pipe; empty, the loader takes
# the vendor driver, which uses the Hyper-V socket. The APEX's init script sets it "on
# init", so build.prop, which init reads first, claims the read-only property empty.
LOADER_PROPS = {
    "ro.vulkan.apex": "",
}

# Factory reset protection is a phone's theft deterrent and needs an frp partition, which
# the DSA disks do not have. With ro.frp.pst empty, system_server starts neither
# PersistentDataBlockService nor, without an oemlock HAL, OemLockService.
FRP_PROPS = {
    "ro.frp.pst": "",
}

# logd keeps the kernel's log in its own buffer too, so `dsa logcat -b kernel` and the
# diagnostics have it. A user build leaves it out by default. The serial console carries the
# kernel's messages only until boot completes (dsa-console.rc).
LOG_PROPS = {
    "ro.logd.kernel": "true",
}

# Keys an app creates with an attestation challenge are attested with the guest KeyMint's own
# batch key (the AOSP software attestation root). Cuttlefish's product properties set
# rkp_only=1, which makes keystore2 take attestation keys from remote key provisioning alone.
# Google's provisioning server gives keys only to devices registered at the factory, so it
# never gives any to DSA, and with rkp_only=1 every key generation that asks for attestation
# failed (KeyStoreException 26, out of keys). With 0, keystore2 hands the request to KeyMint
# without a provisioned key and KeyMint signs with its batch key. The remotely provisioned
# component stays declared, and the attestation still says what is true: a software root, and the
# boot as the host reports it, a locked device and a verified boot when the host checked the image
# with DSA's key (unlocked and unverified from a host built without it, or for an image from before
# image.json was signed). init keeps the last value it reads for a property,
# read-only or not, and reads the product build.prop after every other partition's, so the
# product one decides. The system, system_ext and vendor ramdisk files say 0 too. The vendor
# and odm files carry no line for it (VENDOR_FORBIDDEN_PROPS): init reads them as vendor_init,
# which the platform's policy does not let set it, so a line there is refused and logged.
# The boot state an image says for a host that does not verify the boot (see kernel_cmdline).
# A host that verifies it removes every verified boot word from the command line and gives its own.
OLD_HOST_BOOT_STATE = ("androidboot.verifiedbootstate=orange", "androidboot.vbmeta.device_state=unlocked")

KEY_ATTESTATION_PROPS = {
    "remote_provisioning.tee.rkp_only": "0",
}

# Cuttlefish ships selectable vendor APEX implementations. Its launcher passes
# the selections in bootconfig. DSA does not run that launcher, so choose the
# implementations that can start without Cuttlefish remote services before
# apexd scans the vendor APEX directory.
VENDOR_APEX_BOOTCONFIG = {
    "com.android.hardware.gatekeeper": "com.android.hardware.gatekeeper.nonsecure",
    "com.android.hardware.keymint": "com.android.hardware.keymint.rust_nonsecure",
    "com.android.hardware.graphics.composer": "com.android.hardware.graphics.composer.ranchu",
    "com.google.emulated.camera.provider.hal": "com.google.emulated.camera.provider.hal",
}


def aosp_test_certificates(otatools, root, target_files=None):
    """Lays AOSP's test certificates out at the paths META/apkcerts.txt names them by.

    sign_target_files_apks replaces those certificates with ours in every
    mac_permissions.xml, opening them relative to where it runs, and skips any it cannot
    open without a word. Running it in the returned folder lets it find them; otatools
    ships them under build/target, while apkcerts.txt names build/make/target.

    A certificate otatools does not ship (Bluetooth's, from packages/modules/Bluetooth) is
    taken from target_files' mac_permissions.xml, from the signer whose seinfo is the last
    part of the certificate's name (com.android.bluetooth: bluetooth).
    """
    otatools = Path(otatools)
    found = sorted(otatools.rglob("product/security/platform.x509.pem"))
    if not found:
        raise RuntimeError(f"{otatools} has no AOSP test certificates (product/security/platform.x509.pem)")
    root = Path(root)
    for prefix in ["build/make/target/product/security", "build/target/product/security"]:
        dest = root / prefix
        dest.mkdir(parents=True, exist_ok=True)
        for cert in found[0].parent.iterdir():
            if cert.is_file():
                shutil.copy2(cert, dest / cert.name)
    if target_files is None:
        return root

    with zipfile.ZipFile(target_files) as z:
        names = z.namelist()
        certificates = set(re.findall(r'certificate="([^"]+\.x509\.pem)"', z.read("META/apkcerts.txt").decode()))
        signers = {}
        for name in names:
            if name.endswith("mac_permissions.xml"):
                text = z.read(name).decode()
                for signature, body in re.findall(r'<signer signature="([0-9a-fA-F]+)"\s*>(.*?)</signer>', text, re.S):
                    for seinfo in re.findall(r'<seinfo value="([^"]+)"', body):
                        signers.setdefault(seinfo, signature)
    for certificate in sorted(certificates):
        path = root / certificate
        if path.exists():
            continue
        seinfo = Path(certificate).name[: -len(".x509.pem")].split(".")[-1]
        if seinfo not in signers:
            continue
        der = bytes.fromhex(signers[seinfo])
        body = base64.b64encode(der).decode()
        lines = [body[i : i + 64] for i in range(0, len(body), 64)]
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("-----BEGIN CERTIFICATE-----\n" + "\n".join(lines) + "\n-----END CERTIFICATE-----\n")
    return root


def run(*cmd, **kw):
    print("+", " ".join(str(c) for c in cmd), flush=True)
    subprocess.run([str(c) for c in cmd], check=True, **kw)


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def is_wsl_windows_mount(parts):
    """Whether resolved path parts name a WSL mount of a Windows drive."""
    return len(parts) >= 3 and parts[1] == "mnt"


def use_windows_sparse_file(path, windows=None, wsl_distro=None):
    """Whether `path` is on Windows' NTFS, where WSL ftruncate allocates the whole file."""
    windows = os.name == "nt" if windows is None else windows
    wsl_distro = os.environ.get("WSL_DISTRO_NAME") if wsl_distro is None else wsl_distro
    return windows or (bool(wsl_distro) and is_wsl_windows_mount(path.resolve().parts))


def windows_path(path):
    """The Windows spelling of `path`, from either Windows or WSL."""
    if os.name == "nt":
        return str(path.resolve())
    return subprocess.run(
        ["wslpath", "-w", path], check=True, capture_output=True, text=True
    ).stdout.strip()


def make_raw_disk(path, size):
    """Makes a zero-filled virtual disk without reserving its full size on NTFS."""
    path.unlink(missing_ok=True)
    if use_windows_sparse_file(path):
        path_text = windows_path(path).replace("'", "''")
        command = (
            f"$path = '{path_text}'; New-Item -ItemType File -Force -Path $path | Out-Null; "
            f"fsutil sparse setflag $path; fsutil file seteof $path {size}"
        )
        run("powershell.exe", "-NoProfile", "-Command", command)
    else:
        with open(path, "wb") as f:
            f.truncate(size)


def materialize_backup_gpt(path):
    """Writes the backup GPT through Windows on a Windows sparse file.

    DrvFs can leave the final sparse range unallocated after `sgdisk` writes the backup
    GPT. qemu-img then converts it as zeroes, and the guest loses GPT partition names.
    A GPT with 128 128-byte entries has a 32-sector entry array and one header sector.
    """
    if not use_windows_sparse_file(path):
        return
    path_text = windows_path(path).replace("'", "''")
    command = (
        f"$path = '{path_text}'; $stream = [System.IO.File]::Open($path, 'Open', 'ReadWrite', 'None'); "
        "try { $bytes = New-Object byte[] 16896; $start = $stream.Length - $bytes.Length; "
        "$stream.Position = $start; $read = $stream.Read($bytes, 0, $bytes.Length); "
        "if ($read -ne $bytes.Length) { throw 'the raw disk has no complete backup GPT' }; "
        "$stream.Position = $start; $stream.Write($bytes, 0, $bytes.Length) } finally { $stream.Dispose() }"
    )
    run("powershell.exe", "-NoProfile", "-Command", command)


def command_line_partitions(partitions, uuids=None):
    """Returns the Hyper-V SCSI layout that restores GPT names in early Android init.

    Hyper-V's virtual SCSI controller exposes the GPT partition devices but omits their
    PARTNAME uevent property. The kernel's command-line partition parser supplies those
    names before first-stage init starts. Every range comes from the GPT we just wrote, so
    an AOSP super image changing size does not change the mapping by assumption. The disk is
    named by its GPT GUID, which DSA's kernel reads from the disk, so the names land on the
    system disk whichever kernel name it gets.
    """
    entries = []
    uuids = {} if uuids is None else uuids
    for name, (offset, size) in partitions.items():
        identifier = f"{name}:{uuids[name]}" if name in uuids else name
        entries.append(f"{size}@{offset}({identifier})")
    return f"blkdevparts={SYSTEM_DISK_GUID}:" + ",".join(entries)


# A disk's kernel name (sda, sdb) follows probe order, so nothing in the image may name one.
KERNEL_DISK_NAME = re.compile(r"/dev/(?:block/)?(?:sd|vd)[a-z]+\d*|blkdevparts=(?:[^ ;]*;)*(?:sd|vd)[a-z]+:")


def kernel_disk_names(text):
    """The disk references in `text` that name a disk by its kernel name, not its identity."""
    return KERNEL_DISK_NAME.findall(text)


def without_kernel_disk_entries(text):
    """Returns a mount table without the entries that name a disk by its kernel name. The
    build's own fstab.cf.* tables mount a Cuttlefish disk by probe order (/dev/block/vdc1);
    the VM has no such disk, and on Hyper-V that name could reach another one."""
    return "".join(line for line in text.splitlines(keepends=True)
                   if not kernel_disk_names(line))


def removed_apexes(hwcomposer=False, power=False, gnss=False, sensors=False,
                   camera=False):
    """The vendor APEXes the guest must not have; Cuttlefish's composers too when DSA's
    composer replaces them, its power and health HALs when DSA's replace them, its GNSS HAL
    when DSA's replaces it, its sensors HAL when DSA's replaces it, and its emulated cameras
    when DSA's camera HAL lends the host's."""
    return (REMOVED_APEXES + (CUTTLEFISH_COMPOSER_APEXES if hwcomposer else [])
            + (CUTTLEFISH_POWER_APEXES if power else [])
            + (CUTTLEFISH_GNSS_APEXES if gnss else [])
            + (CUTTLEFISH_SENSORS_APEXES if sensors else [])
            + (CUTTLEFISH_CAMERA_APEXES if camera else []))


def removed(name, hwcomposer=False, power=False, gnss=False, sensors=False, camera=False):
    """Whether a target_files member belongs to an app, a HAL or a service the guest must not have."""
    return (
        name in REMOVED_INIT_SCRIPTS
        or name in REMOVED_SYSTEM_FILES
        or name in REMOVED_VENDOR_FILES
        or any(f"/{app}/" in name for app in REMOVED_APPS)
        or any(
            name in (f"VENDOR/apex/{apex}.apex", f"VENDOR/apex/{apex}.capex")
            for apex in removed_apexes(hwcomposer, power, gnss, sensors, camera)
        )
        or (gnss and cuttlefish_gnss_file(name))
        or (sensors and cuttlefish_sensors_file(name))
    )


def cuttlefish_gnss_file(name):
    """Whether a target_files member is part of a GNSS HAL installed as plain files (its
    binary, init script or VINTF fragment), other than DSA's own."""
    if name in GNSS_FILES:
        return False
    return any(name.startswith(folder) and "gnss" in name[len(folder):].lower()
               for folder in CUTTLEFISH_GNSS_FOLDERS)


def cuttlefish_sensors_file(name):
    """Whether a target_files member is part of a sensors HAL installed as plain files (its
    service, init script, sub-HAL library or sub-HAL list), other than DSA's own. Android 17's
    Cuttlefish has its multi-HAL that way, not in an APEX. Left in the image, init starts it,
    its Cuttlefish sub-HAL finds no sensors control socket to connect to, and it aborts every
    five seconds, filling the log and the tombstones."""
    if name in SENSORS_FILES:
        return False
    if name.startswith(CUTTLEFISH_SENSORS_CONFIG) and name != CUTTLEFISH_SENSORS_CONFIG:
        return True
    return any(name.startswith(folder) and "sensors" in name[len(folder):].lower()
               for folder in CUTTLEFISH_SENSORS_FOLDERS)


def other_sensors_manifest(name, data):
    """Whether a target_files member is a vendor VINTF fragment, not DSA's, that declares a
    sensors HAL. Two declarations of android.hardware.sensors would fail the device's VINTF
    check, so the other one goes when DSA's sensors HAL is installed."""
    return (
        name.startswith("VENDOR/etc/vintf/manifest/")
        and name not in SENSORS_FILES
        and b"<name>android.hardware.sensors</name>" in data
    )


VENDOR_APEX_DIR = "VENDOR/apex/"


def _varint(data, at):
    value = shift = 0
    while at < len(data):
        byte = data[at]
        at += 1
        value |= (byte & 0x7F) << shift
        if not byte & 0x80:
            return value, at
        shift += 7
    raise ValueError("truncated varint")


def apex_module_name(data):
    """The module name in an APEX's (or a compressed APEX's) apex_manifest.pb, or None.

    Variants of one module share it: the nonsecure and the remote KeyMint, the emulated
    cameras and their fastscenecycle build. apexd activates one of them, the one bootconfig
    selects, or whichever is left when nothing selects one."""
    try:
        manifest = zipfile.ZipFile(io.BytesIO(data)).read("apex_manifest.pb")
    except (zipfile.BadZipFile, KeyError):
        return None
    try:
        at = 0
        while at < len(manifest):
            key, at = _varint(manifest, at)
            field, wire = key >> 3, key & 7
            if wire == 2:
                length, at = _varint(manifest, at)
                value = manifest[at:at + length]
                at += length
                if field == 1:
                    return value.decode(errors="replace")
            elif wire == 0:
                _, at = _varint(manifest, at)
            elif wire == 5:
                at += 4
            elif wire == 1:
                at += 8
            else:
                return None
    except ValueError:
        return None
    return None


def vendor_apex_members(names):
    """The vendor APEXes in target_files, by member name."""
    return sorted(n for n in names if n.startswith(VENDOR_APEX_DIR) and n.endswith((".apex", ".capex")))


def apex_file_stem(name):
    """com.google.cf.gnss for VENDOR/apex/com.google.cf.gnss.apex."""
    return name[len(VENDOR_APEX_DIR):].rsplit(".", 1)[0]


def replaced_apex_variants(names, read, removed_names):
    """The vendor APEXes that removed_names does not list but that belong to a module one of
    them belongs to. Removing one variant of a module makes apexd activate another, which
    declares the same HAL as the one that replaced it, and a second declaration of an instance
    fails the whole vendor VINTF manifest: no vendor HAL can register then."""
    removed_names = set(removed_names)
    members = vendor_apex_members(names)
    modules = set(removed_names)
    for name in members:
        if apex_file_stem(name) in removed_names:
            modules.add(apex_module_name(read(name)))
    modules.discard(None)
    return [name for name in members
            if apex_file_stem(name) not in removed_names and apex_module_name(read(name)) in modules]


VINTF_HAL = re.compile(rb"<hal\b([^>]*)>(.*?)</hal>", re.S)
VINTF_COMMENT = re.compile(rb"<!--.*?-->", re.S)


def vintf_instances(data):
    """Every HAL instance a VINTF manifest (or a raw image holding manifests) declares, as
    (format, package, interface, instance). AIDL instances conflict whatever their version;
    HIDL ones only within a major version, which joins the package name."""
    found = set()
    for attributes, body in VINTF_HAL.findall(VINTF_COMMENT.sub(b"", data)):
        fmt = re.search(rb'format="(\w+)"', attributes)
        fmt = fmt.group(1).decode() if fmt else "hidl"
        if fmt not in ("aidl", "hidl"):
            continue
        name = re.search(rb"<name>\s*([^<\s]+)\s*</name>", body)
        if not name:
            continue
        package = name.group(1).decode()
        version = re.search(rb"<version>\s*([0-9]+)", body)
        for fq in re.findall(rb"<fqname>\s*([^<\s]+)\s*</fqname>", body):
            fq = fq.decode()
            major = None
            if fq.startswith("@"):
                major = fq[1:].split(".", 1)[0]
                fq = fq.split("::", 1)[1]
            interface, _, instance = fq.partition("/")
            if fmt == "hidl":
                package_key = f"{package}@{major or (version.group(1).decode() if version else '?')}"
            else:
                package_key = package
            found.add((fmt, package_key, interface, instance))
        for interface_body in re.findall(rb"<interface>(.*?)</interface>", body, re.S):
            interface = re.search(rb"<name>\s*([^<\s]+)\s*</name>", interface_body)
            if not interface:
                continue
            package_key = package if fmt == "aidl" else f"{package}@{version.group(1).decode() if version else '?'}"
            for instance in re.findall(rb"<instance>\s*([^<\s]+)\s*</instance>", interface_body):
                found.add((fmt, package_key, interface.group(1).decode(), instance.decode()))
    return found


# The instance each DSA vendor service registers with servicemanager, by its binary.
# servicemanager refuses a VINTF-stable service no manifest declares, and the service exits.
# dsa-audio serves the primary module the image's audio APEX declares; the rest declare their
# own.
DSA_SERVED_INSTANCES = {
    "VENDOR/bin/dsa-channeld": ("aidl", "io.github.thisisthepy.dsa.channel", "IChannel", "default"),
    "VENDOR/bin/hw/dsa-hwcomposer": ("aidl", "android.hardware.graphics.composer3", "IComposer", "default"),
    "VENDOR/bin/hw/dsa-power": ("aidl", "android.hardware.power", "IPower", "default"),
    "VENDOR/bin/hw/dsa-health": ("aidl", "android.hardware.health", "IHealth", "default"),
    "VENDOR/bin/hw/dsa-gnss": ("aidl", "android.hardware.gnss", "IGnss", "default"),
    "VENDOR/bin/hw/dsa-bluetooth": ("aidl", "android.hardware.bluetooth", "IBluetoothHci", "default"),
    "VENDOR/bin/hw/dsa-codec2": ("aidl", "android.hardware.media.c2", "IComponentStore", "default"),
    "VENDOR/bin/hw/dsa-sensors": ("aidl", "android.hardware.sensors", "ISensors", "default"),
    "VENDOR/bin/hw/dsa-camera": ("aidl", "android.hardware.camera.provider", "ICameraProvider", "internal/0"),
    "VENDOR/bin/hw/dsa-audio": ("aidl", "android.hardware.audio.core", "IModule", "default"),
    # It serves the remotely provisioned component, the secure clock and the shared secret too,
    # which the same fragments declare.
    "VENDOR/bin/hw/dsa-keymint": ("aidl", "android.hardware.security.keymint", "IKeyMintDevice", "default"),
}


def vendor_vintf_problems(names, read, cmdline):
    """What would fail the device's VINTF manifest, or leave a DSA service undeclared, as lines
    for check-image.py. libvintf merges the vendor manifest, its fragments and the fragments
    of every active vendor APEX, and one instance declared twice fails the whole manifest:
    servicemanager then has no device manifest at all, and every vendor HAL exits.

    An APEX counts as active when bootconfig (`cmdline`) selects it for its module, or when
    nothing selects one for that module, as apexd then activates whichever is there."""
    problems = []
    selected = {}
    for part in cmdline.split():
        if part.startswith("androidboot.vendor.apex.") and "=" in part:
            module, value = part[len("androidboot.vendor.apex."):].split("=", 1)
            selected[module] = value
    sources = []
    for name in sorted(names):
        if ((name.startswith(("VENDOR/etc/vintf/", "ODM/etc/vintf/")) and name.endswith(".xml")
             and "compatibility_matrix" not in name)):
            sources.append((name, read(name)))
    for name in vendor_apex_members(names):
        data = read(name)
        module = apex_module_name(data)
        if module in selected and selected[module] != apex_file_stem(name):
            continue
        try:
            outer = zipfile.ZipFile(io.BytesIO(data))
            if CAPEX_ORIGINAL in outer.namelist():
                outer = zipfile.ZipFile(io.BytesIO(outer.read(CAPEX_ORIGINAL)))
            payload = outer.read("apex_payload.img")
        except (zipfile.BadZipFile, KeyError):
            continue
        sources.append((name, payload))
    declared = {}
    for source, data in sources:
        for instance in vintf_instances(data):
            declared.setdefault(instance, []).append(source)
    for (fmt, package, interface, instance), where in sorted(declared.items()):
        if len(where) > 1:
            problems.append(f"{package}.{interface}/{instance} is declared by {', '.join(where)}; two "
                            "declarations fail the vendor VINTF manifest and no vendor HAL can register")
    for binary, instance in DSA_SERVED_INSTANCES.items():
        if binary in names and instance not in declared:
            problems.append(f"no vendor manifest declares {instance[1]}.{instance[2]}/{instance[3]}, so "
                            f"servicemanager refuses {binary.rsplit('/', 1)[-1]} and it exits")
    return problems


XML_HEADER = '<?xml version="1.0" encoding="utf-8"?>\n'
ANDROID_XMLNS = 'xmlns:android="http://schemas.android.com/apk/res/android"'
APP_XMLNS = 'xmlns:app="http://schemas.android.com/apk/res-auto"'


def overlay_manifest(package, target, resource_map=False, priority=100, required_property=None,
                     target_name=None):
    """The manifest of a static overlay of `target` with no code; with `resource_map`, its
    resource map (SYSTEM_OVERLAY_MAP) names what it replaces, and only that. With
    `required_property` (a name and a value), the package manager applies the overlay only
    while that read-only property has that value when it scans the packages at boot. With
    `target_name`, it names the target's overlayable set it replaces resources of: a package
    that declares overlayable sets lets an overlay replace only resources of the set it names,
    and idmap2 maps none of an overlay that names no set, which then never applies."""
    mapping = f'\n        android:targetName="{target_name}"' if target_name else ""
    mapping += f'\n        android:resourcesMap="@xml/{SYSTEM_OVERLAY_MAP}"' if resource_map else ""
    if required_property:
        name, value = required_property
        mapping += (f'\n        android:requiredSystemPropertyName="{name}"'
                    f'\n        android:requiredSystemPropertyValue="{value}"')
    return (
        XML_HEADER
        + f'<manifest {ANDROID_XMLNS}\n'
        f'    package="{package}">\n'
        # Android 14 and later refuse a package that targets an old SDK, and the default is 1.
        '    <uses-sdk android:minSdkVersion="34" android:targetSdkVersion="35" />\n'
        '    <application android:hasCode="false" />\n'
        f'    <overlay android:targetPackage="{target}" android:isStatic="true" android:priority="{priority}"{mapping} />\n'
        '</manifest>\n'
    )


def overlay_apkcerts(apk):
    """The apkcerts.txt line that has signing give an overlay in /vendor/overlay the platform key."""
    return (f'name="{apk}" certificate="build/make/target/product/security/platform.x509.pem" '
            'private_key="build/make/target/product/security/platform.pk8" partition="vendor"')


def overlay_fs_config(apk):
    """The vendor filesystem config lines of an overlay in /vendor/overlay."""
    return ["vendor/overlay 0 0 755 capabilities=0x0", f"vendor/overlay/{apk} 0 0 644 capabilities=0x0"]


def resources_xml(lines):
    """A values file of the given lines."""
    return XML_HEADER + "<resources>\n" + "".join(f"    {line}\n" for line in lines) + "</resources>\n"


def overlay_map(mapping):
    """The resource map of an overlay: each target resource ("type/name") and the overlay's
    resource that replaces it."""
    items = "".join(f'    <item target="{target}" value="@{value}" />\n' for target, value in mapping.items())
    return XML_HEADER + f"<overlay>\n{items}</overlay>\n"


def write_overlay_files(dest, files):
    """Writes each of `files` ({path under dest: text}) into `dest`."""
    for path, text in files.items():
        (dest / path).parent.mkdir(parents=True, exist_ok=True)
        (dest / path).write_text(text)


def write_overlay_record(dest, record):
    """Writes what an overlay was built against (SYSTEM_OVERLAY_RECORD), when `record` says."""
    if record is not None:
        write_overlay_files(dest, {SYSTEM_OVERLAY_RECORD: json.dumps(record, indent=2, sort_keys=True) + "\n"})


def build_overlay(aapt2, framework_res, sources, apk):
    """Compiles and links the overlay whose sources are in `sources` against `framework_res`,
    with its record as an asset when it has one. The APK is unsigned; signing gives it the
    platform key."""
    compiled = sources / "compiled.zip"
    run(aapt2, "compile", "--dir", sources / "res", "-o", compiled)
    assets = ["-A", sources / "assets"] if (sources / "assets").is_dir() else []
    # An overlay's value for a narrower configuration has to stay even when it equals the
    # wider one: the target's own value there (navigation_bar_height at sw900dp) would win
    # over the overlay's default. aapt2 drops such values by default.
    run(aapt2, "link", "-o", apk, "--manifest", sources / "AndroidManifest.xml", "-I", framework_res,
        "--no-resource-deduping", *assets, compiled)
    return apk


def design_style(name, parent, size=None, color=None, extra=()):
    """A text style of the design: Roboto at its bold weight, with `parent`'s other items
    (no parent when `parent` is empty), and the size and colour given."""
    items = [f'<item name="android:fontFamily">{DESIGN_FONT}</item>',
             '<item name="android:textStyle">bold</item>', *extra]
    if size is not None:
        items.append(f'<item name="android:textSize">{size}</item>')
    if color is not None:
        items.append(f'<item name="android:textColor">{color}</item>')
    body = "".join(f"\n        {item}" for item in items)
    return f'<style name="{name}" parent="{parent}">{body}\n    </style>'


def dialog_button_bar():
    """The framework's dialog button bar, with its buttons side by side, sharing its width.

    The ids are the framework's, which AlertController finds the buttons by. ButtonBarLayout
    stacks the buttons when they do not fit, as it did; wrap_content keeps a stacked button
    as wide as its text."""
    def button(number, role):
        return (f'        <Button\n'
                f'            android:id="@android:id/button{number}"\n'
                f'            style="?android:attr/buttonBar{role}ButtonStyle"\n'
                '            android:layout_width="wrap_content"\n'
                '            android:layout_height="wrap_content"\n'
                '            android:layout_weight="1" />\n')
    return (
        XML_HEADER
        + f'<ScrollView {ANDROID_XMLNS}\n'
        '    android:id="@*android:id/buttonPanel"\n'
        '    android:layout_width="match_parent"\n'
        '    android:layout_height="wrap_content"\n'
        '    android:scrollbarAlwaysDrawVerticalTrack="true"\n'
        '    android:scrollIndicators="top|bottom"\n'
        '    android:fillViewport="true"\n'
        '    style="?android:attr/buttonBarStyle">\n'
        '    <com.android.internal.widget.ButtonBarLayout\n'
        '        android:layout_width="match_parent"\n'
        '        android:layout_height="wrap_content"\n'
        '        android:layoutDirection="locale"\n'
        '        android:orientation="horizontal"\n'
        '        android:paddingStart="16dp"\n'
        '        android:paddingEnd="16dp"\n'
        '        android:paddingTop="4dp"\n'
        '        android:paddingBottom="12dp"\n'
        '        android:gravity="bottom">\n'
        + button(3, "Neutral")
        + '        <Space\n'
        '            android:id="@*android:id/spacer"\n'
        '            android:layout_width="0dp"\n'
        '            android:layout_height="0dp"\n'
        '            android:visibility="invisible" />\n'
        + button(2, "Negative")
        + button(1, "Positive")
        + '    </com.android.internal.widget.ButtonBarLayout>\n'
        '</ScrollView>\n'
    )


def toast_layout():
    """The toast an app draws itself: the framework's layout on the rounded toast frame."""
    return (
        XML_HEADER
        + f'<LinearLayout {ANDROID_XMLNS}\n'
        '    android:layout_width="wrap_content"\n'
        '    android:layout_height="wrap_content"\n'
        '    android:orientation="horizontal"\n'
        '    android:gravity="center_vertical"\n'
        '    android:maxWidth="@*android:dimen/toast_width"\n'
        f'    android:background="@*android:drawable/{TOAST_FRAME}"\n'
        '    android:elevation="@*android:dimen/toast_elevation"\n'
        '    android:layout_marginEnd="16dp"\n'
        '    android:layout_marginStart="16dp"\n'
        '    android:paddingStart="20dp"\n'
        '    android:paddingEnd="20dp">\n'
        '    <TextView\n'
        '        android:id="@android:id/message"\n'
        '        android:layout_width="wrap_content"\n'
        '        android:layout_height="wrap_content"\n'
        '        android:ellipsize="end"\n'
        '        android:maxLines="2"\n'
        '        android:paddingTop="12dp"\n'
        '        android:paddingBottom="12dp"\n'
        '        android:textAppearance="@*android:style/TextAppearance.Toast" />\n'
        '</LinearLayout>\n'
    )


def toast_frame():
    """The toast's frame: a pill on the theme's background. The framework's own frame takes
    the theme's colorSurface, which is private to the framework, so an overlay cannot name it;
    every DeviceDefault theme gives colorBackground the same colour."""
    return (
        XML_HEADER
        + f'<shape {ANDROID_XMLNS}\n'
        '    android:shape="rectangle">\n'
        '    <solid android:color="?android:attr/colorBackground" />\n'
        f'    <corners android:radius="{DESIGN_CORNER_DP}dp" />\n'
        '</shape>\n'
    )


def framework_overlay_sources(dest, record=None):
    """Writes the framework overlay's manifest, values and layouts into `dest`, with what it
    was built against when `record` says."""
    (dest / "res/values").mkdir(parents=True, exist_ok=True)
    (dest / "AndroidManifest.xml").write_text(overlay_manifest(FRAMEWORK_OVERLAY_PACKAGE, "android"))
    integers = "".join(f'    <integer name="{name}">{value}</integer>\n'
                       for name, value in FRAMEWORK_OVERLAY_INTEGERS.items())
    booleans = "".join(f'    <bool name="{name}">{str(value).lower()}</bool>\n'
                       for name, value in FRAMEWORK_OVERLAY_BOOLEANS.items())
    strings = "".join(f'    <string name="{name}" translatable="false">{value}</string>\n'
                      for name, value in FRAMEWORK_OVERLAY_STRINGS.items())
    (dest / "res/values/dsa.xml").write_text(
        f'<?xml version="1.0" encoding="utf-8"?>\n<resources>\n{integers}{booleans}{strings}</resources>\n')
    write_overlay_files(dest, {
        "res/values/dsa_design.xml": resources_xml(
            [f'<color name="{name}">{value}</color>' for name, value in DESIGN_COLORS.items()]
            + [f'<dimen name="{name}">{value}</dimen>' for name, value in DESIGN_FRAMEWORK_DIMENS.items()]
            + [design_style(name, f"@*android:style/{parent}") for name, parent in DESIGN_FRAMEWORK_TITLES.items()]),
        f"res/layout/{DIALOG_BUTTON_BAR_LAYOUT}.xml": dialog_button_bar(),
        f"res/layout/{TOAST_LAYOUT}.xml": toast_layout(),
        f"res/drawable/{TOAST_FRAME}.xml": toast_frame(),
        **status_bar_overlay_files(),
        **navigation_bar_overlay_files(),
    })
    write_overlay_record(dest, record)


def framework_overlaid():
    """Every framework resource the framework overlay replaces, by name: it has no resource
    map, so the framework matches its resources to its own by name."""
    return ([f"integer/{name}" for name in FRAMEWORK_OVERLAY_INTEGERS]
            + [f"bool/{name}" for name in FRAMEWORK_OVERLAY_BOOLEANS]
            + [f"string/{name}" for name in FRAMEWORK_OVERLAY_STRINGS]
            + [f"dimen/{name}" for name in STATUS_BAR_DIMENS]
            + [f"dimen/{name}" for name in NAVIGATION_BAR_DIMENS]
            + FRAMEWORK_DESIGN_OVERLAID)


def build_framework_overlay(aapt2, framework_res, work, record=None):
    """Builds the framework overlay APK (unsigned; signing gives it the platform key)."""
    sources = work / "framework-overlay"
    shutil.rmtree(sources, ignore_errors=True)
    framework_overlay_sources(sources, record)
    return build_overlay(aapt2, framework_res, sources, sources / "DsaFrameworkOverlay.apk")


def settings_overlay_sources(dest, record=None):
    """Writes the Settings overlay's manifest, its resource map, its back button drawables
    and the design's resources (cards, large titles, the home page) into `dest`, and what it
    was built against when `record` says."""
    write_overlay_files(dest, {
        **settings_overlay_files(),
        f"res/xml/{SETTINGS_OVERLAY_MAP}.xml": overlay_map(settings_overlay_map()),
    })
    write_overlay_record(dest, record)


def settings_overlay_map():
    """What the Settings overlay replaces ("type/name" in Settings) and with which of its own
    resources. The ids and attributes map onto themselves: nothing reads their values, and
    the map makes the framework rewrite the overlay layouts' references to them into
    Settings' ids."""
    mapping = {name: name for name in SETTINGS_OVERLAID}
    mapping.update({f"bool/{name}": f"bool/{name}" for name in SETTINGS_OVERLAY_BOOLEANS})
    mapping[f"style/{SETTINGS_TITLE_THEME}"] = "style/DsaAppBarTheme"
    mapping[f"style/{SETTINGS_TITLE_THEME_PARENT}"] = f"style/{SETTINGS_TITLE_THEME_PARENT}"
    mapping["attr/expanded"] = "attr/expanded"
    mapping[f"layout/{SETTINGS_HOME_LAYOUT}"] = f"layout/{SETTINGS_HOME_LAYOUT}"
    mapping.update({f"id/{name}": f"id/{name}" for name in SETTINGS_HOME_IDS})
    mapping.update({f"attr/{name}": f"attr/{name}" for name in SETTINGS_HOME_ATTRS})
    return mapping


def settings_overlay_files():
    """The Settings overlay's manifest and resource files, by their path in its sources.

    The drawables and values SettingsLib keeps in -v36 folders are here in the same folders:
    an overlay's value is used only where its configuration matches at least as well as the
    one it replaces."""
    files = {
        "AndroidManifest.xml": overlay_manifest(SETTINGS_OVERLAY_PACKAGE, SETTINGS_OVERLAY_TARGET,
                                                resource_map=True),
        "res/values/dsa.xml": resources_xml(
            [*SETTINGS_HOME_ATTRS.values(), '<attr name="expanded" format="boolean" />']),
        "res/values/dsa_config.xml": resources_xml(
            [f'<bool name="{name}">{str(value).lower()}</bool>'
             for name, value in SETTINGS_OVERLAY_BOOLEANS.items()]),
        f"res/layout/{SETTINGS_HOME_LAYOUT}.xml": settings_home_layout(large_title=False),
        f"res/layout-h{DESIGN_TALL_WINDOW_DP}dp/{SETTINGS_HOME_LAYOUT}.xml": settings_home_layout(large_title=True),
        f"res/drawable/{SETTINGS_SEARCH_ICON}.xml": search_icon(),
    }
    for folder, expanded in SETTINGS_TITLE_EXPANDS.items():
        files[f"res/{folder}/dsa_title.xml"] = resources_xml([
            f'<style name="DsaAppBarTheme" parent="@style/{SETTINGS_TITLE_THEME_PARENT}">'
            f'<item name="expanded">{str(expanded).lower()}</item></style>'])
    # The stand-in for Material's theme: only for watches, so Settings' own is always used.
    files["res/values-watch/dsa_stand_ins.xml"] = resources_xml(
        [f'<style name="{SETTINGS_TITLE_THEME_PARENT}" parent="" />'])
    for folder, theme in (("drawable-v36", "light"), ("drawable-night-v36", "dark")):
        files[f"res/{folder}/{SETTINGS_BACK_ICON}.xml"] = settings_back_icon(theme)
    for folder, theme in (("drawable", "light"), ("drawable-night", "dark")):
        files[f"res/{folder}/{SETTINGS_SEARCH_ICON}_background.xml"] = search_background(theme)
    return files


def search_icon():
    """A magnifying glass, drawn for DSA: a ring and its handle."""
    return (
        XML_HEADER
        + f'<vector {ANDROID_XMLNS}\n'
        '    android:width="24dp"\n'
        '    android:height="24dp"\n'
        '    android:viewportWidth="24"\n'
        '    android:viewportHeight="24"\n'
        '    android:tint="?android:attr/textColorSecondary">\n'
        '    <path\n'
        '        android:strokeColor="@android:color/white"\n'
        '        android:strokeWidth="2"\n'
        '        android:strokeLineCap="round"\n'
        '        android:pathData="M10,4A6,6 0,1 1,10,16A6,6 0,1 1,10,4Z M14.5,14.5L20,20" />\n'
        '</vector>\n'
    )


def search_background(theme):
    """The home page's search bar: a pill on the cards' surface."""
    return (
        XML_HEADER
        + f'<shape {ANDROID_XMLNS}\n'
        '    android:shape="rectangle">\n'
        f'    <solid android:color="@*android:color/system_surface_bright_{theme}" />\n'
        f'    <corners android:radius="{DESIGN_CORNER_DP}dp" />\n'
        '</shape>\n'
    )


def settings_home_layout(large_title):
    """Settings' home page: Settings' own layout of its lists, under an app bar with the
    search bar, and with `large_title` the large title above the search bar.

    The title scrolls away with the list (scroll|snap) and leaves the search bar as the
    toolbar. The home page's code sets the search bar's click and the container's padding by
    their ids, which are Settings' own; the text is the framework's, in every language."""
    title = (
        '        <TextView\n'
        '            android:layout_width="match_parent"\n'
        f'            android:layout_height="{DESIGN_TITLE_AREA_DP}dp"\n'
        '            android:gravity="center"\n'
        '            android:paddingStart="?android:attr/listPreferredItemPaddingStart"\n'
        '            android:paddingEnd="?android:attr/listPreferredItemPaddingEnd"\n'
        '            android:maxLines="2"\n'
        '            android:ellipsize="end"\n'
        '            android:text="@*android:string/global_action_settings"\n'
        f'            android:textSize="{DESIGN_LARGE_TITLE_DP}dp"\n'
        f'            android:fontFamily="{DESIGN_FONT}"\n'
        '            android:textStyle="bold"\n'
        '            android:textColor="?android:attr/textColorPrimary"\n'
        '            android:accessibilityHeading="true"\n'
        '            app:layout_scrollFlags="scroll|snap" />\n'
    ) if large_title else ""
    return (
        XML_HEADER
        + '<androidx.coordinatorlayout.widget.CoordinatorLayout\n'
        f'    {ANDROID_XMLNS}\n'
        f'    {APP_XMLNS}\n'
        '    android:id="@+id/settings_homepage_container"\n'
        '    android:layout_width="match_parent"\n'
        '    android:layout_height="match_parent">\n'
        '    <androidx.core.widget.NestedScrollView\n'
        '        android:id="@+id/main_content_scrollable_container"\n'
        '        android:layout_width="match_parent"\n'
        '        android:layout_height="match_parent"\n'
        '        app:layout_behavior="com.android.settings.widget.HomepageAppBarScrollingViewBehavior">\n'
        '        <LinearLayout\n'
        '            android:id="@+id/homepage_container"\n'
        '            android:layout_width="match_parent"\n'
        '            android:layout_height="wrap_content"\n'
        '            android:layout_marginTop="-8dp"\n'
        '            android:orientation="vertical">\n'
        '            <FrameLayout\n'
        '                android:id="@+id/suggestion_content"\n'
        '                android:layout_width="match_parent"\n'
        '                android:layout_height="wrap_content"\n'
        '                android:layout_marginStart="?android:attr/listPreferredItemPaddingStart"\n'
        '                android:layout_marginEnd="?android:attr/listPreferredItemPaddingEnd" />\n'
        '            <FrameLayout\n'
        '                android:id="@+id/contextual_cards_content"\n'
        '                android:layout_width="match_parent"\n'
        '                android:layout_height="wrap_content"\n'
        '                android:layout_marginStart="4dp"\n'
        '                android:layout_marginEnd="4dp" />\n'
        '            <FrameLayout\n'
        '                android:id="@+id/main_content"\n'
        '                android:layout_width="match_parent"\n'
        '                android:layout_height="wrap_content"\n'
        '                android:animateLayoutChanges="true" />\n'
        '        </LinearLayout>\n'
        '    </androidx.core.widget.NestedScrollView>\n'
        '    <com.google.android.material.appbar.AppBarLayout\n'
        '        android:id="@+id/app_bar"\n'
        '        android:layout_width="match_parent"\n'
        '        android:layout_height="wrap_content"\n'
        '        android:background="?android:attr/colorBackground"\n'
        '        android:touchscreenBlocksFocus="false"\n'
        '        android:keyboardNavigationCluster="false">\n'
        + title
        + '        <LinearLayout\n'
        '            android:id="@+id/app_bar_container"\n'
        '            android:layout_width="match_parent"\n'
        '            android:layout_height="wrap_content"\n'
        '            android:orientation="horizontal"\n'
        '            android:paddingTop="8dp"\n'
        '            android:paddingBottom="8dp"\n'
        '            android:paddingStart="?android:attr/listPreferredItemPaddingStart"\n'
        '            android:paddingEnd="?android:attr/listPreferredItemPaddingEnd"\n'
        '            android:background="?android:attr/colorBackground">\n'
        '            <LinearLayout\n'
        '                android:id="@+id/search_action_bar"\n'
        '                android:layout_width="match_parent"\n'
        '                android:layout_height="wrap_content"\n'
        '                android:minHeight="56dp"\n'
        '                android:gravity="center_vertical"\n'
        '                android:orientation="horizontal"\n'
        '                android:paddingStart="20dp"\n'
        '                android:paddingEnd="20dp"\n'
        '                android:clickable="true"\n'
        '                android:focusable="true"\n'
        '                android:focusedByDefault="true"\n'
        '                android:clipToOutline="true"\n'
        f'                android:background="@drawable/{SETTINGS_SEARCH_ICON}_background"\n'
        '                android:foreground="?android:attr/selectableItemBackground">\n'
        '                <ImageView\n'
        '                    android:layout_width="24dp"\n'
        '                    android:layout_height="24dp"\n'
        '                    android:importantForAccessibility="no"\n'
        f'                    android:src="@drawable/{SETTINGS_SEARCH_ICON}" />\n'
        '                <TextView\n'
        '                    android:id="@+id/search_bar_title"\n'
        '                    android:layout_width="wrap_content"\n'
        '                    android:layout_height="wrap_content"\n'
        '                    android:layout_marginStart="12dp"\n'
        '                    android:paddingEnd="8dp"\n'
        '                    android:text="@android:string/search_go"\n'
        '                    android:textSize="16sp"\n'
        '                    android:textColor="?android:attr/textColorSecondary" />\n'
        '            </LinearLayout>\n'
        '        </LinearLayout>\n'
        '    </com.google.android.material.appbar.AppBarLayout>\n'
        '</androidx.coordinatorlayout.widget.CoordinatorLayout>\n'
    )


def settings_back_icon(theme):
    """The toolbar back icon with its circle centred in the 56 dp navigation button.

    SettingsLib's own icon is a 56 dp layer list whose 40 dp circle starts 16 dp in, so the
    circle's centre sits 8 dp right of the button's. The framework draws the button's hover
    layer and ripple around the button's centre, 8 dp left of the circle. Here the circle has
    8 dp on each side: the same 56 dp, so the button and the title keep their places."""
    inset = f'android:start="{SETTINGS_BACK_INSET_DP}dp" android:end="{SETTINGS_BACK_INSET_DP}dp"'
    return (
        '<?xml version="1.0" encoding="utf-8"?>\n'
        '<layer-list xmlns:android="http://schemas.android.com/apk/res/android">\n'
        f'    <item {inset}>\n'
        '        <shape>\n'
        '            <size android:width="40dp" android:height="40dp" />\n'
        f'            <solid android:color="@*android:color/system_surface_container_highest_{theme}" />\n'
        '            <corners android:radius="100dp" />\n'
        '        </shape>\n'
        '    </item>\n'
        f'    <item android:width="16dp" android:height="16dp" android:gravity="center" {inset}>\n'
        '        <vector android:width="16dp" android:height="16dp"\n'
        '            android:viewportWidth="16" android:viewportHeight="16"\n'
        f'            android:tint="@*android:color/system_on_surface_variant_{theme}"\n'
        '            android:autoMirrored="true">\n'
        f'            <path android:fillColor="@android:color/white" android:pathData="{SETTINGS_BACK_ARROW}" />\n'
        '        </vector>\n'
        '    </item>\n'
        '</layer-list>\n'
    )


def build_settings_overlay(aapt2, framework_res, work, record=None):
    """Builds the Settings overlay APK (unsigned; signing gives it the platform key)."""
    sources = work / "settings-overlay"
    shutil.rmtree(sources, ignore_errors=True)
    settings_overlay_sources(sources, record)
    return build_overlay(aapt2, framework_res, sources, sources / "DsaSettingsOverlay.apk")


def design_overlay_resources(apk):
    """The resource files of one of DESIGN_OVERLAYS, by their path in its sources, and its
    resource map: each target resource and the overlay's resource that replaces it."""
    if apk == "DsaDocumentsUiOverlay.apk":
        return ({"res/values/dsa.xml": resources_xml(
            [f'<bool name="{key.split("/", 1)[1]}">{value}</bool>' for key, value in DOCUMENTSUI_DESIGN.items()])},
            {key: key for key in DOCUMENTSUI_DESIGN})
    if apk == "DsaPermissionControllerOverlay.apk":
        # The dialog's title view takes its size and place from the style, which it names as
        # its style: the style says them all, with no parent of PermissionController's.
        place = ['<item name="android:layout_width">match_parent</item>',
                 '<item name="android:layout_height">wrap_content</item>',
                 '<item name="android:gravity">center</item>']
        files = {f"res/{folder}/dsa.xml": resources_xml([design_style(
            "DsaPermissionTitle", "", "24sp", f"@*android:color/system_on_surface_{theme}", place)])
            for folder, theme in (("values-v36", "light"), ("values-night-v36", "dark"))}
        return files, {f"style/{PERMISSION_TITLE_STYLE}": "style/DsaPermissionTitle"}
    if apk == "DsaPackageInstallerOverlay.apk":
        styles = [design_style(ours, "@android:style/TextAppearance.DeviceDefault.Headline",
                               f"{size}sp" if size else None,
                               "?android:attr/textColorPrimary" if size else None)
                  for ours, size in PACKAGE_INSTALLER_TITLES.values()]
        return ({"res/values/dsa.xml": resources_xml(styles)},
                {f"style/{name}": f"style/{ours}" for name, (ours, _) in PACKAGE_INSTALLER_TITLES.items()})
    if apk == "DsaIntentResolverOverlay.apk":
        return ({"res/values/dsa.xml": resources_xml(
            [f'<dimen name="{key.split("/", 1)[1]}">{value}</dimen>' for key, value in INTENT_RESOLVER_DESIGN.items()])},
            {key: key for key in INTENT_RESOLVER_DESIGN})
    if apk == GAPPS_FRAMEWORK_OVERLAY_APK:
        lines = []
        for key, value in GAPPS_FRAMEWORK_OVERLAY.items():
            kind, name = key.split("/", 1)
            text = str(value).lower() if kind == "bool" else value
            extra = ' translatable="false"' if kind == "string" else ""
            lines.append(f'<{kind} name="{name}"{extra}>{text}</{kind}>')
        return {"res/values/dsa.xml": resources_xml(lines)}, {key: key for key in GAPPS_FRAMEWORK_OVERLAY}
    if apk == SETTINGS_PROVIDER_OVERLAY_APK:
        return ({"res/values/dsa.xml": resources_xml(
            [f'<bool name="{key.split("/", 1)[1]}">{str(value).lower()}</bool>'
             for key, value in SETTINGS_PROVIDER_DEFAULTS.items()])},
            {key: key for key in SETTINGS_PROVIDER_DEFAULTS})
    raise ValueError(f"{apk} is not one of the design's overlays")


def system_overlay(apk):
    """The entry of SYSTEM_OVERLAYS for the overlay file `apk`."""
    return next(overlay for overlay in SYSTEM_OVERLAYS if overlay["apk"] == apk)


def design_overlay_sources(dest, apk, record=None):
    """Writes the sources of one of DESIGN_OVERLAYS into `dest`: its manifest, resource map
    and resources, and what it was built against when `record` says."""
    overlay = system_overlay(apk)
    files, mapping = design_overlay_resources(apk)
    write_overlay_files(dest, {
        "AndroidManifest.xml": overlay_manifest(overlay["package"], overlay["target"], resource_map=True,
                                                priority=overlay.get("priority", 100),
                                                required_property=overlay.get("required_property"),
                                                target_name=overlay.get("overlayable")),
        **files,
        f"res/xml/{SYSTEM_OVERLAY_MAP}.xml": overlay_map(mapping),
    })
    write_overlay_record(dest, record)


def build_design_overlay(aapt2, framework_res, work, apk, record=None):
    """Builds one of DESIGN_OVERLAYS (unsigned; signing gives it the platform key)."""
    sources = work / f"overlay-{Path(apk).stem}"
    shutil.rmtree(sources, ignore_errors=True)
    design_overlay_sources(sources, apk, record)
    return build_overlay(aapt2, framework_res, sources, sources / apk)


def overlaid_resources(apk):
    """The resources ("type/name") the overlay file `apk` replaces in the package it overlays."""
    if apk == "DsaFrameworkOverlay.apk":
        return framework_overlaid()
    if apk == "DsaSettingsOverlay.apk":
        return list(settings_overlay_map())
    return list(design_overlay_resources(apk)[1])


# A compiled resource table (resources.arsc): a table chunk holding a string pool and one
# package chunk per package. A package holds its type names and its entry names (key
# strings), then per type a spec chunk with a flag word per entry (whether the entry is
# public among them) and a type chunk per configuration, each with an offset per entry.
# framework-res keeps its private attributes in a type of their own, ARSC_PRIVATE_ATTR, so
# the public ones keep their ids.
ARSC_TABLE = 0x0002
ARSC_PACKAGE = 0x0200
ARSC_TYPE = 0x0201
ARSC_TYPE_SPEC = 0x0202
ARSC_SPEC_PUBLIC = 0x40000000
ARSC_PRIVATE_ATTR = "^attr-private"
ARSC_TYPE_SPARSE = 0x01
ARSC_TYPE_OFFSET16 = 0x02
ARSC_ENTRY_COMPACT = 0x0008
ARSC_NO_ENTRY = 0xFFFFFFFF
ARSC_NO_ENTRY16 = 0xFFFF


def _arsc_entry_offsets(table, at, flags, count):
    """The index and offset of each entry a type chunk holds, from its offset array at `at`."""
    if flags & ARSC_TYPE_SPARSE:
        pairs = [struct.unpack_from("<HH", table, at + 4 * i) for i in range(count)]
        return [(index, 4 * offset) for index, offset in pairs]
    if flags & ARSC_TYPE_OFFSET16:
        offsets = struct.unpack_from(f"<{count}H", table, at)
        return [(index, 4 * offset) for index, offset in enumerate(offsets) if offset != ARSC_NO_ENTRY16]
    offsets = struct.unpack_from(f"<{count}I", table, at)
    return [(index, offset) for index, offset in enumerate(offsets) if offset != ARSC_NO_ENTRY]


ARSC_TYPE_DIMENSION = 0x05
ARSC_UNIT_DIP = 1
BASE_DENSITY = 160  # the density at which a dp is one pixel
ARSC_CONFIG_DENSITY = 14  # where the density sits in a type chunk's configuration
ARSC_CONFIG_SMALLEST_WIDTH = 30  # where the smallest screen width in dp sits there


def complex_dimension(data):
    """The value and unit of a compiled dimension (Android's complex value format): a signed
    24-bit mantissa, a radix and a unit."""
    mantissa = struct.unpack("<i", struct.pack("<I", data & 0xFFFFFF00))[0] / 256
    return mantissa / (1 << (0, 7, 15, 23)[(data >> 4) & 3]), data & 0xF


def arsc_dimensions(table):
    """{(name, density): (value, unit)} of each dimension a compiled resource table defines,
    by the density of its configuration (0 where it has none)."""
    return {(name, density): value for name, density, _, value in arsc_dimension_entries(table)}


def arsc_dimension_entries(table):
    """(name, density, smallest width, (value, unit)) of each dimension a compiled resource
    table defines, in each configuration: the configuration's density and smallest screen width
    in dp (each 0 where it has none)."""
    chunk_type, header_size, _ = struct.unpack_from("<HHI", table, 0)
    if chunk_type != ARSC_TABLE:
        raise ValueError("not a compiled resource table")
    found = []
    offset = header_size
    while offset < len(table):
        chunk_type, header_size, size = struct.unpack_from("<HHI", table, offset)
        if chunk_type == ARSC_PACKAGE:
            type_strings, _, key_strings = struct.unpack_from("<III", table, offset + 8 + 4 + 256)
            types = xml_strings(table, offset + type_strings)
            keys = xml_strings(table, offset + key_strings)
            child = offset + header_size
            while child < offset + size:
                kind, child_header, child_size = struct.unpack_from("<HHI", table, child)
                if kind == ARSC_TYPE:
                    type_id, flags, _, count, entries_start = struct.unpack_from("<BBHII", table, child + 8)
                    density = struct.unpack_from("<H", table, child + 20 + ARSC_CONFIG_DENSITY)[0]
                    config_size = struct.unpack_from("<I", table, child + 20)[0]
                    smallest_width = (struct.unpack_from("<H", table, child + 20 + ARSC_CONFIG_SMALLEST_WIDTH)[0]
                                      if config_size >= ARSC_CONFIG_SMALLEST_WIDTH + 2 else 0)
                    if types[type_id - 1] == "dimen":
                        for _, entry in _arsc_entry_offsets(table, child + child_header, flags, count):
                            at = child + entries_start + entry
                            first, entry_flags = struct.unpack_from("<HH", table, at)
                            if entry_flags & ARSC_ENTRY_COMPACT:
                                key, data_type, data = first, entry_flags >> 8, struct.unpack_from("<I", table, at + 4)[0]
                            else:
                                key = struct.unpack_from("<I", table, at + 4)[0]
                                data_type, data = struct.unpack_from("<BI", table, at + first + 3)
                            if data_type == ARSC_TYPE_DIMENSION:
                                found.append((keys[key], density, smallest_width, complex_dimension(data)))
                child += child_size
        offset += size
    return found


ARSC_TYPE_BOOLEAN = 0x12
ARSC_ENTRY_COMPLEX = 0x0001


def arsc_booleans(table):
    """{name: [value]} of each boolean a compiled resource table defines: its value in each
    configuration it has one in."""
    chunk_type, header_size, _ = struct.unpack_from("<HHI", table, 0)
    if chunk_type != ARSC_TABLE:
        raise ValueError("not a compiled resource table")
    found = {}
    offset = header_size
    while offset < len(table):
        chunk_type, header_size, size = struct.unpack_from("<HHI", table, offset)
        if chunk_type == ARSC_PACKAGE:
            type_strings, _, key_strings = struct.unpack_from("<III", table, offset + 8 + 4 + 256)
            types = xml_strings(table, offset + type_strings)
            keys = xml_strings(table, offset + key_strings)
            child = offset + header_size
            while child < offset + size:
                kind, child_header, child_size = struct.unpack_from("<HHI", table, child)
                if kind == ARSC_TYPE:
                    type_id, flags, _, count, entries_start = struct.unpack_from("<BBHII", table, child + 8)
                    if types[type_id - 1] == "bool":
                        for _, entry in _arsc_entry_offsets(table, child + child_header, flags, count):
                            at = child + entries_start + entry
                            first, entry_flags = struct.unpack_from("<HH", table, at)
                            if entry_flags & ARSC_ENTRY_COMPACT:
                                key, data_type, data = first, entry_flags >> 8, struct.unpack_from("<I", table, at + 4)[0]
                            elif entry_flags & ARSC_ENTRY_COMPLEX:
                                continue
                            else:
                                key = struct.unpack_from("<I", table, at + 4)[0]
                                data_type, data = struct.unpack_from("<BI", table, at + first + 3)
                            if data_type == ARSC_TYPE_BOOLEAN:
                                found.setdefault(keys[key], []).append(data != 0)
                child += child_size
        offset += size
    return found


def settings_overlay_problems(table):
    """What is wrong with the switches of the Settings overlay's resource table: each of
    SETTINGS_OVERLAY_BOOLEANS must be there, with that value in every configuration."""
    found = arsc_booleans(table)
    problems = []
    for name, value in SETTINGS_OVERLAY_BOOLEANS.items():
        if name not in found:
            problems.append(f"{name} has no value")
        elif any(other != value for other in found[name]):
            problems.append(f"{name} is {str(not value).lower()}, not {str(value).lower()}")
    return problems


def adaptive_brightness_overlay_problems(table):
    """What is wrong with the framework overlay's resource table for adaptive brightness: it
    must say the device has none (ADAPTIVE_BRIGHTNESS false) in every configuration."""
    found = arsc_booleans(table).get(ADAPTIVE_BRIGHTNESS)
    if not found:
        return [f"{ADAPTIVE_BRIGHTNESS} has no value"]
    if any(found):
        return [f"{ADAPTIVE_BRIGHTNESS} is true, not false"]
    return []


def settings_brightness_problems(apk):
    """What Settings.apk still has of the Display page's brightness rows
    (SETTINGS_PREFERENCES_WITHOUT_BRIGHTNESS): the category itself, or a page that is not
    there at all, which lays the Display page out some other way."""
    with zipfile.ZipFile(io.BytesIO(apk)) as z:
        files = set(z.namelist())
    problems = [f"{xml} is missing" for xml in SETTINGS_PREFERENCES_WITHOUT_BRIGHTNESS if xml not in files]
    return problems + apk_edits_left(apk, keys=SETTINGS_PREFERENCES_WITHOUT_BRIGHTNESS)


def status_bar_overlay_problems(table):
    """What is wrong with the status bar heights of the framework overlay's resource table:
    each STATUS_BAR_DIMENS value must be there for every density status_bar_heights names and
    come to the title bar's pixels there, as getDimensionPixelSize rounds them, and the value
    without a density must be the highest of them."""
    found = arsc_dimensions(table)
    heights = status_bar_heights()
    problems = []
    for name in STATUS_BAR_DIMENS:
        for density, dp in sorted(heights.items()) + [(0, max(heights.values()))]:
            value = found.get((name, density))
            wanted = int(dp * (density or BASE_DENSITY) / BASE_DENSITY + 0.5)
            if value is None:
                problems.append(f"{name} has no value for {density or 'any'} dpi")
            elif value[1] != ARSC_UNIT_DIP or int(value[0] * (density or BASE_DENSITY) / BASE_DENSITY + 0.5) != wanted:
                problems.append(f"{name} is {value[0]:g} (unit {value[1]}) at {density or 'any'} dpi, not "
                                f"the title bar's {wanted} px there")
    return problems


def navigation_bar_overlay_problems(table):
    """What is wrong with the navigation bar heights of the framework overlay's resource
    table: each NAVIGATION_BAR_DIMENS value must be there for every smallest width the
    framework gives it a value of its own at (NAVIGATION_BAR_SMALLEST_WIDTHS), and be
    NAVIGATION_BAR_HEIGHT_DP in dp in every configuration it has."""
    entries = arsc_dimension_entries(table)
    problems = []
    for name in NAVIGATION_BAR_DIMENS:
        values = [(sw, density, value) for found, density, sw, value in entries if found == name]
        for sw in NAVIGATION_BAR_SMALLEST_WIDTHS:
            if not any(found_sw == sw and density == 0 for found_sw, density, _ in values):
                problems.append(f"{name} has no value for {f'a smallest width of {sw} dp' if sw else 'any width'}")
        for sw, density, (dp, unit) in sorted(values):
            if unit != ARSC_UNIT_DIP or dp != NAVIGATION_BAR_HEIGHT_DP:
                where = f"sw{sw}dp" if sw else "any width"
                problems.append(f"{name} is {dp:g} (unit {unit}) at {where}"
                                f"{f' and {density} dpi' if density else ''}, not {NAVIGATION_BAR_HEIGHT_DP} dp")
    return problems


def arsc_resource_names(table):
    """The resources a compiled resource table defines in any configuration, as "type/name"."""
    return set(arsc_resources(table))


def arsc_resources(table):
    """The resources a compiled resource table defines in any configuration, as "type/name",
    each with whether it is public. A private attribute of framework-res is "attr/name", as
    a reference names it."""
    chunk_type, header_size, _ = struct.unpack_from("<HHI", table, 0)
    if chunk_type != ARSC_TABLE:
        raise ValueError("not a compiled resource table")
    resources = {}
    offset = header_size
    while offset < len(table):
        chunk_type, header_size, size = struct.unpack_from("<HHI", table, offset)
        if chunk_type == ARSC_PACKAGE:
            # After the chunk header: the package id, its name (128 UTF-16 units), then the
            # offsets of its type and key string pools from the package's start.
            type_strings, _, key_strings = struct.unpack_from("<III", table, offset + 8 + 4 + 256)
            types = xml_strings(table, offset + type_strings)
            keys = xml_strings(table, offset + key_strings)
            specs = {}
            child = offset + header_size
            while child < offset + size:
                kind, child_header, child_size = struct.unpack_from("<HHI", table, child)
                if kind == ARSC_TYPE_SPEC:
                    type_id, _, _, count = struct.unpack_from("<BBHI", table, child + 8)
                    specs[type_id] = struct.unpack_from(f"<{count}I", table, child + child_header)
                elif kind == ARSC_TYPE:
                    type_id, flags, _, count, entries_start = struct.unpack_from("<BBHII", table, child + 8)
                    kind_name = types[type_id - 1]
                    kind_name = "attr" if kind_name == ARSC_PRIVATE_ATTR else kind_name
                    spec = specs.get(type_id, ())
                    for index, entry in _arsc_entry_offsets(table, child + child_header, flags, count):
                        at = child + entries_start + entry
                        first, entry_flags = struct.unpack_from("<HH", table, at)
                        key = first if entry_flags & ARSC_ENTRY_COMPACT else struct.unpack_from("<I", table, at + 4)[0]
                        public = index < len(spec) and bool(spec[index] & ARSC_SPEC_PUBLIC)
                        name = f"{kind_name}/{keys[key]}"
                        resources[name] = resources.get(name, False) or public
                child += child_size
        offset += size
    return resources


# A package's overlayable sets: a chunk per set, with its name and actor (256 UTF-16 units
# each), holding a chunk per policy: the policy's flags, then the IDs of its resources.
ARSC_OVERLAYABLE = 0x0204
ARSC_OVERLAYABLE_POLICY = 0x0205
# The policy an overlay in /vendor/overlay meets: its partition's.
OVERLAYABLE_POLICY_VENDOR = 0x00000004


def arsc_overlayables(table):
    """Each overlayable set a compiled resource table declares, by name: the policies of the
    set (their flags, combined) and its resources ("type/name") under each policy, as
    {name: [(flags, {"type/name"})]}. A table that declares none gives {}."""
    chunk_type, header_size, _ = struct.unpack_from("<HHI", table, 0)
    if chunk_type != ARSC_TABLE:
        raise ValueError("not a compiled resource table")
    found = {}
    offset = header_size
    while offset < len(table):
        chunk_type, header_size, size = struct.unpack_from("<HHI", table, offset)
        if chunk_type == ARSC_PACKAGE:
            package_id = struct.unpack_from("<I", table, offset + 8)[0]
            type_strings, _, key_strings = struct.unpack_from("<III", table, offset + 8 + 4 + 256)
            types = xml_strings(table, offset + type_strings)
            keys = xml_strings(table, offset + key_strings)
            names, sets = {}, []
            child = offset + header_size
            while child < offset + size:
                kind, child_header, child_size = struct.unpack_from("<HHI", table, child)
                if kind == ARSC_TYPE:
                    type_id, flags, _, count, entries_start = struct.unpack_from("<BBHII", table, child + 8)
                    kind_name = types[type_id - 1]
                    for index, entry in _arsc_entry_offsets(table, child + child_header, flags, count):
                        at = child + entries_start + entry
                        first, entry_flags = struct.unpack_from("<HH", table, at)
                        key = first if entry_flags & ARSC_ENTRY_COMPACT else struct.unpack_from("<I", table, at + 4)[0]
                        names[(package_id << 24) | (type_id << 16) | index] = f"{kind_name}/{keys[key]}"
                elif kind == ARSC_OVERLAYABLE:
                    name = table[child + 8:child + 8 + 512].decode("utf-16-le").split("\0", 1)[0]
                    policies = []
                    inner = child + child_header
                    while inner < child + child_size:
                        inner_kind, inner_header, inner_size = struct.unpack_from("<HHI", table, inner)
                        if inner_kind == ARSC_OVERLAYABLE_POLICY:
                            flags, count = struct.unpack_from("<II", table, inner + 8)
                            policies.append((flags, struct.unpack_from(f"<{count}I", table, inner + inner_header)))
                        inner += inner_size
                    sets.append((name, policies))
                child += child_size
            for name, policies in sets:
                found.setdefault(name, []).extend(
                    (flags, {names.get(ref, f"0x{ref:08x}") for ref in refs}) for flags, refs in policies)
        offset += size
    return found


def overlayable_problems(overlay, overlaid, table):
    """What keeps the overlay `overlay` (an entry of SYSTEM_OVERLAYS) from replacing
    `overlaid` ("type/name") in the package whose resource table is `table`. A package that
    declares overlayable sets lets an overlay replace only resources of the set its manifest
    names, under a policy the overlay meets (/vendor/overlay: the vendor partition's); idmap2
    maps nothing of an overlay that names no set or another one, and it is never applied. A
    package that declares none lets a preinstalled overlay replace anything, whatever it names."""
    sets = arsc_overlayables(table)
    name = overlay.get("overlayable")
    if not sets:
        return []
    if not name:
        return [f"{overlay['target']} declares overlayable sets ({', '.join(sorted(sets))}) and the overlay "
                "names none, so idmap2 maps none of its resources"]
    if name not in sets:
        return [f"it names the overlayable set {name}, which {overlay['target']} does not declare "
                f"(it declares {', '.join(sorted(sets))})"]
    allowed = set().union(*(names for flags, names in sets[name] if flags & OVERLAYABLE_POLICY_VENDOR))
    listed = set().union(*(names for _, names in sets[name]))
    problems = []
    for resource in sorted(overlaid):
        if resource not in listed:
            problems.append(f"{resource} is not in {overlay['target']}'s overlayable set {name}")
        elif resource not in allowed:
            problems.append(f"{resource} is in {overlay['target']}'s overlayable set {name}, but not under the "
                            "vendor partition's policy an overlay in /vendor/overlay meets")
    return problems


# What an overlay's sources name of the framework: android: attributes on elements and in
# style items, and @android:, @*android: and ?android: references.
FRAMEWORK_ATTRIBUTE = re.compile(r'(?<![\w:])android:(\w+)\s*=')
FRAMEWORK_STYLE_ITEM = re.compile(r'<item\s+name="android:(\w+)"')
FRAMEWORK_REFERENCE = re.compile(r'([@?])(\*?)android:(?:(\w+)/)?([\w.]+)')


def framework_references(sources):
    """Every framework resource the overlay sources in `sources` name, by the text that names
    it: the resource ("type/name") and whether the overlay needs it public. aapt2 links an
    overlay to framework-res only through its public resources, except where a reference
    says @*android:, which may name a private one; an attribute has no such form."""
    references = {}
    for path in sorted(Path(sources).rglob("*.xml")):
        text = path.read_text()
        for match in [*FRAMEWORK_ATTRIBUTE.finditer(text), *FRAMEWORK_STYLE_ITEM.finditer(text)]:
            references[f"android:{match[1]}"] = (f"attr/{match[1]}", True)
        for match in FRAMEWORK_REFERENCE.finditer(text):
            sigil, private, kind, name = match.groups()
            kind = kind or ("attr" if sigil == "?" else None)
            if kind is not None:
                references[match[0]] = (f"{kind}/{name}", sigil == "?" or not private)
    return references


def framework_reference_problems(sources, framework_table):
    """What the overlay sources in `sources` name of the framework that aapt2 would not link
    against `framework_table`, the image's framework-res: a resource it lacks, or one it
    keeps private that the overlay names as public."""
    resources = arsc_resources(framework_table)
    problems = []
    for text, (name, needs_public) in sorted(framework_references(sources).items()):
        if name not in resources:
            problems.append(f"{text} names {name}, which this image's framework-res does not have")
        elif needs_public and not resources[name]:
            problems.append(f"{text} names {name}, which this image's framework-res keeps private, "
                            "and an overlay can name only its public resources there")
    return problems


def apk_resource_table(apk):
    """An APK's compiled resource table."""
    with zipfile.ZipFile(io.BytesIO(apk)) as z:
        return z.read("resources.arsc")


def table_digest(apk):
    """The SHA-256 of an APK's compiled resource table, or None for a file that is no APK
    with one."""
    try:
        return hashlib.sha256(apk_resource_table(apk)).hexdigest()
    except (zipfile.BadZipFile, KeyError):
        return None


def missing_overlaid(overlaid, table):
    """What of `overlaid` ("type/name") the package whose resource table is `table` lacks: an
    overlay written for another build of it, which would overlay nothing there."""
    return sorted(set(overlaid) - arsc_resource_names(table))


def overlay_record(target, framework_table, target_table):
    """What an overlay of `target` is built against: the SHA-256 of the framework-res and
    target resource tables it was checked with. Signing changes neither table."""
    return {"target": target,
            "framework_res": hashlib.sha256(framework_table).hexdigest(),
            "target_resources": hashlib.sha256(target_table).hexdigest()}


def system_overlay_record_of(apk):
    """The record (SYSTEM_OVERLAY_RECORD) an overlay APK carries, or None."""
    try:
        with zipfile.ZipFile(io.BytesIO(apk)) as z:
            return json.loads(z.read(SYSTEM_OVERLAY_RECORD))
    except (zipfile.BadZipFile, KeyError, ValueError):
        return None


def apk_named(names, suffix):
    """The target_files name of the APK that ends with `suffix`, or None."""
    return next((name for name in names if name == suffix or name.endswith(suffix)), None)


def system_overlay_targets(z, otatools, work, env, replaced=None):
    """The resource table of each package a system screen overlay overlays, by overlay file,
    read from the target_files `z`: from the APK, or for PermissionController from inside the
    permission APEX, which otatools unpacks. An APK `replaced` maps from its target_files name to
    the bytes the image carries instead (a default app in the published app's place, DocumentsUI)
    is read from there, so the overlay is built against the app the image has."""
    replaced = replaced or {}
    names = sorted(set(z.namelist()) | (set(replaced) - {PERMISSION_CONTROLLER_IMAGE}))
    tables = {}
    for overlay in SYSTEM_OVERLAYS:
        if overlay["target_apk"] is not None:
            name = apk_named(names, overlay["target_apk"])
            if name is None:
                raise ValueError(f"the image has no {overlay['target_apk'].lstrip('/')}, which "
                                 f"{overlay['apk']} overlays")
            tables[overlay["apk"]] = apk_resource_table(replaced[name] if name in replaced else z.read(name))
            continue
        apex = next((n for n in PERMISSION_APEXES if n in names), None)
        if apex is None:
            raise ValueError(f"the image has no permission APEX, whose {PERMISSION_CONTROLLER_APK} "
                             f"{overlay['apk']} overlays")
        folder = Path(work).resolve() / "apex-overlay-target"
        _, payload = apex_payload(z.read(apex), apex, Path(otatools).resolve(), folder, env)
        apks = sorted(payload.rglob(PERMISSION_CONTROLLER_APK))
        if not apks:
            raise ValueError(f"{apex} has no {PERMISSION_CONTROLLER_APK}, which {overlay['apk']} overlays")
        # The overlay is built against the PermissionController the image carries.
        built = replaced.get(PERMISSION_CONTROLLER_IMAGE)
        tables[overlay["apk"]] = apk_resource_table(built if built is not None else apks[0].read_bytes())
        shutil.rmtree(folder, ignore_errors=True)
    return tables


def system_overlay_sources(dest, apk, record=None):
    """Writes the sources of the system screen overlay file `apk` into `dest`."""
    if apk == "DsaFrameworkOverlay.apk":
        framework_overlay_sources(dest, record)
    elif apk == "DsaSettingsOverlay.apk":
        settings_overlay_sources(dest, record)
    else:
        design_overlay_sources(dest, apk, record)


def build_system_overlays(aapt2, framework_res, work, tables):
    """Builds every system screen overlay against `framework_res`, each first checked against
    the resource table of the package it overlays (`tables`, by overlay file): an overlay
    that would replace a resource the package lacks was written for another build, and the
    image is not made. Returns the framework overlay, the Settings overlay and the others
    ({file name: APK})."""
    framework_table = tables["DsaFrameworkOverlay.apk"]
    records = {}
    unlinkable = []
    for overlay in SYSTEM_OVERLAYS:
        apk = overlay["apk"]
        missing = missing_overlaid(overlaid_resources(apk), tables[apk])
        if missing:
            raise ValueError(f"{apk} replaces {', '.join(missing)}, which {overlay['target']} in this "
                             "image does not have: the overlay was written for another build of it")
        refused = overlayable_problems(overlay, overlaid_resources(apk), tables[apk])
        if refused:
            raise ValueError(f"{apk} would never be applied, so {overlay['without']}: {'; '.join(refused)}")
        records[apk] = overlay_record(overlay["target"], framework_table, tables[apk])
        # Every overlay's references are checked before any is linked, so one run names them
        # all, where aapt2 would stop at the first.
        sources = Path(work) / "overlay-references" / Path(apk).stem
        shutil.rmtree(sources, ignore_errors=True)
        system_overlay_sources(sources, apk)
        unlinkable += [f"{apk}: {problem}" for problem in framework_reference_problems(sources, framework_table)]
        shutil.rmtree(sources, ignore_errors=True)
    if unlinkable:
        raise ValueError("the overlays name framework resources that cannot be linked against this image's "
                         "framework-res:\n  " + "\n  ".join(unlinkable))
    framework_overlay = build_framework_overlay(aapt2, framework_res, work, records["DsaFrameworkOverlay.apk"])
    settings_overlay = build_settings_overlay(aapt2, framework_res, work, records["DsaSettingsOverlay.apk"])
    others = {apk: build_design_overlay(aapt2, framework_res, work, apk, records[apk]) for apk in DESIGN_OVERLAYS}
    return framework_overlay, settings_overlay, others


def system_overlay_problems(names, read):
    """What is wrong with the system screen overlays in a target_files whose names are `names`
    and whose files `read` reads: one missing, or one built against another framework-res or
    another build of the app it overlays. PermissionController is inside the permission APEX,
    which takes otatools to read; make-image.py checks its overlay against it."""
    problems = []
    framework = table_digest(read(FRAMEWORK_RES)) if FRAMEWORK_RES in names else None
    for overlay in SYSTEM_OVERLAYS:
        path = f"VENDOR/overlay/{overlay['apk']}"
        if path not in names:
            problems.append(f"{path} is missing, so {overlay['without']}")
            continue
        record = system_overlay_record_of(read(path))
        if not isinstance(record, dict) or record.get("target") != overlay["target"]:
            problems.append(f"{path} does not say which framework-res and {overlay['target']} it was built "
                            "against, so nothing shows it matches this image")
            continue
        if framework is not None and record.get("framework_res") != framework:
            problems.append(f"{path} was built against another framework-res than this image's, so its "
                            "references into the framework may name other resources")
        target = apk_named(names, overlay["target_apk"]) if overlay["target_apk"] else None
        if target is not None and record.get("target_resources") != table_digest(read(target)):
            problems.append(f"{path} was built for another build of {overlay['target']} than {target}, so "
                            "what it replaces may not be there")
        if path == FRAMEWORK_OVERLAY_APK:
            with zipfile.ZipFile(io.BytesIO(read(path))) as apk:
                table = apk.read("resources.arsc") if "resources.arsc" in apk.namelist() else None
            try:
                found = status_bar_overlay_problems(table) if table is not None else ["it has no resource table"]
            except (ValueError, IndexError, struct.error):
                found = ["its resource table cannot be read"]
            if found:
                problems.append(f"{path}: {'; '.join(found)}, so an app that pads by the status bar's height "
                                "does not line up with the window's title bar")
            if table is not None and not found:
                try:
                    found = navigation_bar_overlay_problems(table)
                except (ValueError, IndexError, struct.error):
                    found = ["its resource table cannot be read"]
                if found:
                    problems.append(f"{path}: {'; '.join(found)}, so an app that pads by the navigation bar's "
                                    "height leaves an empty band along the window's bottom edge")
                try:
                    found = adaptive_brightness_overlay_problems(table)
                except (ValueError, IndexError, struct.error):
                    found = ["its resource table cannot be read"]
                if found:
                    problems.append(f"{path}: {'; '.join(found)}, so Settings offers adaptive brightness, which "
                                    "sets a brightness the guest's display does not pass to the host")
        if path == SETTINGS_OVERLAY_APK:
            try:
                found = settings_overlay_problems(apk_resource_table(read(path)))
            except (zipfile.BadZipFile, KeyError):
                found = ["it has no resource table"]
            except (ValueError, IndexError, struct.error):
                found = ["its resource table cannot be read"]
            if found:
                problems.append(f"{path}: {'; '.join(found)}, so Settings' Safety & emergency page asks the "
                                "emergency information app, which the image leaves out, and Settings ends "
                                "when the page opens")
    return problems


def find_aapt2():
    """aapt2 from the Android SDK's newest build-tools, or None."""
    for variable in ("ANDROID_HOME", "ANDROID_SDK_ROOT"):
        sdk = os.environ.get(variable)
        if sdk:
            found = sorted(Path(sdk).glob("build-tools/*/aapt2"),
                           key=lambda p: [int(x) if x.isdigit() else 0 for x in re.split(r"[.-]", p.parent.name)])
            if found:
                return found[-1]
    return None


# Android's compiled XML (ResXMLTree): a file of chunks, each with a type, a header size and
# a size. The tree is a string pool, a resource map, then one node chunk per namespace,
# element start, element end and text.
XML_FILE = 0x0003
XML_STRING_POOL = 0x0001
XML_START_ELEMENT = 0x0102
XML_END_ELEMENT = 0x0103
XML_NO_INDEX = 0xFFFFFFFF
XML_TYPE_STRING = 0x03
XML_UTF8 = 0x100


def xml_strings(axml, offset):
    """The strings of the compiled XML string pool at `offset`."""
    _, header_size, _, count, _, flags, strings_start, _ = struct.unpack_from("<HHIIIIII", axml, offset)
    utf8 = flags & XML_UTF8
    strings = []
    for i in range(count):
        (start,) = struct.unpack_from("<I", axml, offset + header_size + 4 * i)
        at = offset + strings_start + start
        if utf8:
            # The length in characters, then in bytes; each is one byte, or two with the high bit set.
            for _ in range(2):
                length = axml[at]
                at += 1
                if length & 0x80:
                    length = ((length & 0x7F) << 8) | axml[at]
                    at += 1
            strings.append(axml[at:at + length].decode("utf-8"))
        else:
            (length,) = struct.unpack_from("<H", axml, at)
            at += 2
            if length & 0x8000:
                (low,) = struct.unpack_from("<H", axml, at)
                length = ((length & 0x7FFF) << 16) | low
                at += 2
            strings.append(axml[at:at + 2 * length].decode("utf-16-le"))
    return strings


def remove_xml_elements(axml, attribute, values):
    """Removes from compiled XML each element, with everything inside it, whose `attribute`
    (in any namespace) is one of `values`. Returns the new file and the values it removed."""
    file_type, file_header, _ = struct.unpack_from("<HHI", axml, 0)
    if file_type != XML_FILE:
        raise ValueError("not a compiled Android XML file")
    strings = []
    kept = [axml[:file_header]]
    removed_values = []
    skipping = 0
    offset = file_header
    while offset < len(axml):
        chunk_type, header_size, size = struct.unpack_from("<HHI", axml, offset)
        chunk = axml[offset:offset + size]
        if chunk_type == XML_STRING_POOL:
            strings = xml_strings(axml, offset)
        if skipping:
            if chunk_type == XML_START_ELEMENT:
                skipping += 1
            elif chunk_type == XML_END_ELEMENT:
                skipping -= 1
        elif chunk_type == XML_START_ELEMENT:
            attribute_start, attribute_size, attribute_count = struct.unpack_from(
                "<HHH", axml, offset + header_size + 8)
            for i in range(attribute_count):
                at = offset + header_size + attribute_start + i * attribute_size
                _, name, raw, _, _, data_type, data = struct.unpack_from("<IIIHBBI", axml, at)
                index = raw if raw != XML_NO_INDEX else (data if data_type == XML_TYPE_STRING else None)
                if strings[name] == attribute and index is not None and strings[index] in values:
                    removed_values.append(strings[index])
                    skipping = 1
                    break
            if not skipping:
                kept.append(chunk)
        else:
            kept.append(chunk)
        offset += size
    result = b"".join(kept)
    return result[:4] + struct.pack("<I", len(result)) + result[8:], removed_values


XML_RESOURCE_MAP = 0x0180
XML_TYPE_DIMENSION = 0x05
XML_COMPLEX_UNIT_DIP = 0x01
ANDROID_NS = "http://schemas.android.com/apk/res/android"


def xml_dimension_dp(dp):
    """A whole number of dp as compiled XML stores a dimension: the value, then its unit."""
    return dp << 8 | XML_COMPLEX_UNIT_DIP


XML_TYPE_BOOLEAN = 0x12
XML_START_NAMESPACE = 0x0100
XML_END_NAMESPACE = 0x0101
XML_CDATA = 0x0104
ANDROID_PADDING_BOTTOM = 0x010100D9
ANDROID_CLIP_TO_PADDING = 0x010100EB
# The names of the framework attributes set_xml_dimensions may add to a file that names them
# nowhere yet, by resource id.
XML_ATTRIBUTE_NAMES = {ANDROID_PADDING_BOTTOM: "paddingBottom", ANDROID_CLIP_TO_PADDING: "clipToPadding"}


def xml_value(value):
    """An attribute value as compiled XML stores it, its type and its data: a whole number of
    dp, or a boolean."""
    if isinstance(value, bool):
        return XML_TYPE_BOOLEAN, 0xFFFFFFFF if value else 0
    return XML_TYPE_DIMENSION, xml_dimension_dp(value)


def xml_value_text(value):
    """An attribute value of set_xml_dimensions as a message names it."""
    return str(value).lower() if isinstance(value, bool) else f"{value} dp"


def add_xml_attribute_name(axml, attribute):
    """Compiled XML that names one more framework attribute (by resource id, one of
    XML_ATTRIBUTE_NAMES), for an element to carry. aapt2 keeps the attribute names at the head
    of the string pool in resource id order, with their ids in the resource map beside them:
    the name and the id go in at that place, and every string index from there on moves up by
    one. A file that already names the attribute is returned as it is."""
    file_type, file_header, _ = struct.unpack_from("<HHI", axml, 0)
    if file_type != XML_FILE:
        raise ValueError("not a compiled Android XML file")
    chunks = []
    offset = file_header
    while offset < len(axml):
        chunk_type, header_size, size = struct.unpack_from("<HHI", axml, offset)
        chunks.append((chunk_type, header_size, offset, size))
        offset += size
    resource_map = next((c for c in chunks if c[0] == XML_RESOURCE_MAP), None)
    if resource_map is None:
        raise ValueError("the compiled XML has no framework attribute at all")
    _, map_header, map_offset, map_size = resource_map
    ids = list(struct.unpack_from(f"<{(map_size - map_header) // 4}I", axml, map_offset + map_header))
    if attribute in ids:
        return axml
    if attribute not in XML_ATTRIBUTE_NAMES:
        raise ValueError(f"the compiled XML names no attribute {attribute:#x}, and its name is not known to add")
    text = XML_ATTRIBUTE_NAMES[attribute]
    index = sum(1 for i in ids if i < attribute)

    def moved(at, chunk):
        (value,) = struct.unpack_from("<I", chunk, at)
        if value != XML_NO_INDEX and value >= index:
            struct.pack_into("<I", chunk, at, value + 1)

    def moved_value(at, chunk):
        # A typed value: its size, a zero, its type and its data, a string index for a string.
        if chunk[at + 3] == XML_TYPE_STRING:
            moved(at + 4, chunk)

    out = [axml[:file_header]]
    for chunk_type, header_size, offset, size in chunks:
        chunk = bytearray(axml[offset:offset + size])
        if chunk_type == XML_STRING_POOL:
            _, _, _, count, style_count, flags, strings_start, _ = struct.unpack_from("<HHIIIIII", chunk, 0)
            if style_count:
                raise ValueError("the compiled XML's strings carry styles")
            utf8 = flags & XML_UTF8
            entries = []
            for start in struct.unpack_from(f"<{count}I", chunk, header_size):
                at = strings_start + start
                if utf8:
                    for _ in range(2):
                        length = chunk[at]
                        at += 1
                        if length & 0x80:
                            length = ((length & 0x7F) << 8) | chunk[at]
                            at += 1
                    entries.append(bytes(chunk[strings_start + start:at + length + 1]))
                else:
                    (length,) = struct.unpack_from("<H", chunk, at)
                    at += 2
                    if length & 0x8000:
                        length = ((length & 0x7FFF) << 16) | struct.unpack_from("<H", chunk, at)[0]
                        at += 2
                    entries.append(bytes(chunk[strings_start + start:at + 2 * length + 2]))
            if utf8:
                encoded = text.encode("utf-8")
                entries.insert(index, bytes([len(text), len(encoded)]) + encoded + b"\0")
            else:
                entries.insert(index, struct.pack("<H", len(text)) + text.encode("utf-16-le") + b"\0\0")
            starts, data = [], b""
            for entry in entries:
                starts.append(len(data))
                data += entry
            data += bytes(-len(data) % 4)
            new_start = header_size + 4 * len(entries)
            # The pool is no longer in the order its sorted flag promises.
            chunk = bytearray(struct.pack("<HHIIIIII", XML_STRING_POOL, header_size, new_start + len(data),
                                          len(entries), 0, flags & ~1, new_start, 0)
                              + bytes(chunk[28:header_size]) + struct.pack(f"<{len(starts)}I", *starts) + data)
        elif chunk_type == XML_RESOURCE_MAP:
            ids.insert(index, attribute)
            chunk = bytearray(struct.pack("<HHI", XML_RESOURCE_MAP, header_size, header_size + 4 * len(ids))
                              + bytes(chunk[8:header_size]) + struct.pack(f"<{len(ids)}I", *ids))
        elif chunk_type in (XML_START_NAMESPACE, XML_END_NAMESPACE, XML_START_ELEMENT, XML_END_ELEMENT, XML_CDATA):
            moved(12, chunk)  # the node's comment
            moved(header_size, chunk)
            if chunk_type == XML_CDATA:
                moved_value(header_size + 4, chunk)
            else:
                moved(header_size + 4, chunk)
            if chunk_type == XML_START_ELEMENT:
                attribute_start, attribute_size, count = struct.unpack_from("<HHH", chunk, header_size + 8)
                for i in range(count):
                    at = header_size + attribute_start + i * attribute_size
                    for field in (0, 4, 8):  # the attribute's namespace, name and text
                        moved(at + field, chunk)
                    moved_value(at + 12, chunk)
        out.append(bytes(chunk))
    result = b"".join(out)
    return result[:4] + struct.pack("<I", len(result)) + result[8:]


class _UnnamedAttribute(Exception):
    """An element is to get an attribute the compiled XML names nowhere."""


def set_xml_dimensions(axml, edits):
    """Compiled XML with, for each (element, attribute, value) in `edits`, that framework
    attribute (by resource id, such as android:paddingBottom) of every `element` set to
    `value` (a whole number of dp, or a boolean), added in its place where the element lacks
    it. An attribute no element of the file uses yet gets its name added first (see
    add_xml_attribute_name). Returns the new file and the number of attributes it changed or
    added."""
    while True:
        try:
            return _set_xml_attributes(axml, edits)
        except _UnnamedAttribute as unnamed:
            axml = add_xml_attribute_name(axml, unnamed.args[0])


def _set_xml_attributes(axml, edits):
    file_type, file_header, _ = struct.unpack_from("<HHI", axml, 0)
    if file_type != XML_FILE:
        raise ValueError("not a compiled Android XML file")
    strings, resource_ids = [], []
    out = [axml[:file_header]]
    changed = 0
    offset = file_header
    while offset < len(axml):
        chunk_type, header_size, size = struct.unpack_from("<HHI", axml, offset)
        chunk = bytearray(axml[offset:offset + size])
        if chunk_type == XML_STRING_POOL:
            strings = xml_strings(axml, offset)
        elif chunk_type == XML_RESOURCE_MAP:
            entries = (size - header_size) // 4
            resource_ids = list(struct.unpack_from(f"<{entries}I", axml, offset + header_size))
        elif chunk_type == XML_START_ELEMENT:
            _, name, attribute_start, attribute_size, count = struct.unpack_from("<IIHHH", chunk, header_size)
            for element, attribute, dp in edits:
                if strings[name] != element:
                    continue
                kind, value = xml_value(dp)
                first = header_size + attribute_start
                ids = []
                for i in range(count):
                    _, attribute_name = struct.unpack_from("<II", chunk, first + i * attribute_size)
                    ids.append(resource_ids[attribute_name] if attribute_name < len(resource_ids) else None)
                if attribute in ids:
                    at = first + ids.index(attribute) * attribute_size
                    if struct.unpack_from("<BI", chunk, at + 15) == (kind, value):
                        continue
                    struct.pack_into("<IHBBI", chunk, at + 8, XML_NO_INDEX, 8, 0, kind, value)
                    changed += 1
                    continue
                if ANDROID_NS not in strings:
                    raise ValueError(f"the compiled XML names no framework attribute to add to {element}")
                if attribute not in resource_ids:
                    raise _UnnamedAttribute(attribute)
                # aapt2 orders an element's attributes by resource id, and the framework reads
                # them in step with the attributes a view asks for, which are in that order too.
                position = sum(1 for i in ids if i is not None and i < attribute)
                entry = struct.pack("<IIIHBBI", strings.index(ANDROID_NS), resource_ids.index(attribute),
                                    XML_NO_INDEX, 8, 0, kind, value)
                at = first + position * attribute_size
                chunk[at:at] = entry + bytes(attribute_size - len(entry))
                count += 1
                struct.pack_into("<H", chunk, header_size + 12, count)
                # The id, class and style attributes are named by their position, from 1.
                for field in (14, 16, 18):
                    (index,) = struct.unpack_from("<H", chunk, header_size + field)
                    if index > position:
                        struct.pack_into("<H", chunk, header_size + field, index + 1)
                struct.pack_into("<I", chunk, 4, len(chunk))
                changed += 1
        out.append(bytes(chunk))
        offset += size
    result = b"".join(out)
    return result[:4] + struct.pack("<I", len(result)) + result[8:], changed


XML_TYPE_ATTRIBUTE = 0x02


def set_xml_theme_attributes(axml, edits):
    """Compiled XML with, for each (element, attribute name) in `edits`, that attribute of
    every `element` set to the theme's value of the same attribute (?attr/name). The attribute
    is found by its name, in any namespace, as an app's own attributes (app:expanded) have ids
    that differ from build to build; its id comes from the file's resource map. An element
    without the attribute is left as it is. Returns the new file and the number of attributes
    it changed."""
    file_type, file_header, _ = struct.unpack_from("<HHI", axml, 0)
    if file_type != XML_FILE:
        raise ValueError("not a compiled Android XML file")
    out = bytearray(axml)
    strings, resource_ids = [], []
    changed = 0
    offset = file_header
    while offset < len(axml):
        chunk_type, header_size, size = struct.unpack_from("<HHI", axml, offset)
        if chunk_type == XML_STRING_POOL:
            strings = xml_strings(axml, offset)
        elif chunk_type == XML_RESOURCE_MAP:
            entries = (size - header_size) // 4
            resource_ids = list(struct.unpack_from(f"<{entries}I", axml, offset + header_size))
        elif chunk_type == XML_START_ELEMENT:
            _, name, attribute_start, attribute_size, count = struct.unpack_from("<IIHHH", axml, offset + header_size)
            for element, attribute in edits:
                if strings[name] != element:
                    continue
                for i in range(count):
                    at = offset + header_size + attribute_start + i * attribute_size
                    _, attribute_name = struct.unpack_from("<II", axml, at)
                    if strings[attribute_name] != attribute:
                        continue
                    if attribute_name >= len(resource_ids):
                        raise ValueError(f"the compiled XML gives {attribute} of {element} no resource id")
                    reference = resource_ids[attribute_name]
                    if struct.unpack_from("<BI", out, at + 15) == (XML_TYPE_ATTRIBUTE, reference):
                        continue
                    struct.pack_into("<IHBBI", out, at + 8, XML_NO_INDEX, 8, 0, XML_TYPE_ATTRIBUTE, reference)
                    changed += 1
        offset += size
    return bytes(out), changed


def _uleb128(data, at):
    value = shift = 0
    while True:
        byte = data[at]
        at += 1
        value |= (byte & 0x7F) << shift
        shift += 7
        if byte < 0x80:
            return value, at


# Width in 16-bit code units of each Dalvik opcode (the payload pseudo-instructions are
# handled where they are met).
DEX_INSTRUCTION_UNITS = [1] * 256
for _ops, _units in [
    ((0x02, 0x05, 0x08, 0x13, 0x15, 0x16, 0x19, 0x1A, 0x1C, 0x1F, 0x20, 0x22, 0x23, 0x29, 0xFE, 0xFF), 2),
    ((0x03, 0x06, 0x09, 0x14, 0x17, 0x1B, 0x24, 0x25, 0x26, 0x2A, 0x2B, 0x2C, 0xFC, 0xFD), 3),
    ((0x18,), 5),
    ((0xFA, 0xFB), 4),
    (tuple(range(0x2D, 0x3E)) + tuple(range(0x44, 0x6E)) + tuple(range(0x90, 0xB0)) + tuple(range(0xD0, 0xE3)), 2),
    (tuple(range(0x6E, 0x73)) + tuple(range(0x74, 0x79)), 3),
]:
    for _op in _ops:
        DEX_INSTRUCTION_UNITS[_op] = _units
DEX_INVOKES = set(range(0x6E, 0x73)) | set(range(0x74, 0x79))
DEX_MOVE_RESULTS = {0x0A, 0x0B, 0x0C}


def dex_ids(dex):
    """The "Lclass;->name" of each method a dex file refers to and its shorty, by method
    index, and the "Lclass;->name" of each field it refers to, by field index."""
    if dex[:4] != b"dex\n":
        raise ValueError("not a dex file")
    (_, string_off, type_count, type_off, proto_count, proto_off, field_count, field_off,
     method_count, method_off) = struct.unpack_from("<10I", dex, 56)

    def string(index):
        _, at = _uleb128(dex, struct.unpack_from("<I", dex, string_off + 4 * index)[0])
        return dex[at:dex.index(0, at)].decode("utf-8", "replace")

    types = [string(struct.unpack_from("<I", dex, type_off + 4 * i)[0]) for i in range(type_count)]
    shorties = [string(struct.unpack_from("<I", dex, proto_off + 12 * i)[0]) for i in range(proto_count)]
    refs, method_shorty, fields = [], [], []
    for i in range(method_count):
        class_index, proto_index, name_index = struct.unpack_from("<HHI", dex, method_off + 8 * i)
        refs.append(f"{types[class_index]}->{string(name_index)}")
        method_shorty.append(shorties[proto_index])
    for i in range(field_count):
        class_index, _, name_index = struct.unpack_from("<HHI", dex, field_off + 8 * i)
        fields.append(f"{types[class_index]}->{string(name_index)}")
    return refs, method_shorty, fields


def dex_methods(dex):
    """{"Lclass;->name": [(code_off, shorty)]} for each method a dex file defines with code,
    and the "Lclass;->name" of each method it refers to, by method index."""
    refs, method_shorty, _ = dex_ids(dex)
    class_count, class_off = struct.unpack_from("<2I", dex, 96)
    defined = {}
    for i in range(class_count):
        data_off = struct.unpack_from("<I", dex, class_off + 32 * i + 24)[0]
        if not data_off:
            continue
        counts = []
        at = data_off
        for _ in range(4):
            count, at = _uleb128(dex, at)
            counts.append(count)
        for _ in range(2 * (counts[0] + counts[1])):
            _, at = _uleb128(dex, at)
        for group in (counts[2], counts[3]):
            index = 0
            for _ in range(group):
                delta, at = _uleb128(dex, at)
                index += delta
                _, at = _uleb128(dex, at)
                code_off, at = _uleb128(dex, at)
                if code_off:
                    defined.setdefault(refs[index], []).append((code_off, method_shorty[index]))
    return defined, refs


def dex_instructions(dex, code_off):
    """(offset, opcode) of each instruction in a code item, skipping switch and array data."""
    count = struct.unpack_from("<I", dex, code_off + 12)[0]
    start = code_off + 16
    unit = 0
    while unit < count:
        at = start + 2 * unit
        first = struct.unpack_from("<H", dex, at)[0]
        if first == 0x0100:
            unit += 4 + 2 * struct.unpack_from("<H", dex, at + 2)[0]
        elif first == 0x0200:
            unit += 2 + 4 * struct.unpack_from("<H", dex, at + 2)[0]
        elif first == 0x0300:
            width, size = struct.unpack_from("<HI", dex, at + 2)
            unit += 4 + (width * size + 1) // 2
        else:
            yield at, first & 0xFF
            unit += DEX_INSTRUCTION_UNITS[first & 0xFF]


# The Dalvik instructions the code replacements below are written in, by mnemonic: the
# opcode and the instruction format, named as the Dalvik executable format names them.
DEX_ASSEMBLY = {
    "nop": (0x00, "10x"), "move": (0x01, "12x"), "move-result": (0x0A, "11x"),
    "move-result-object": (0x0C, "11x"), "return-void": (0x0E, "10x"), "return": (0x0F, "11x"),
    "return-object": (0x11, "11x"), "const/4": (0x12, "11n"), "const/high16": (0x15, "21h"),
    "goto": (0x28, "10t"), "if-ge": (0x35, "22t"), "if-eqz": (0x38, "21t"),
    "if-nez": (0x39, "21t"),
    "iget": (0x52, "22c"), "iget-object": (0x54, "22c"), "sget": (0x60, "21c"),
    "sget-object": (0x62, "21c"), "sput-object": (0x69, "21c"),
    "invoke-virtual": (0x6E, "35c"), "invoke-super": (0x6F, "35c"), "invoke-direct": (0x70, "35c"),
    "invoke-static": (0x71, "35c"), "float-to-int": (0x87, "12x"),
    "add-float/2addr": (0xC6, "12x"), "mul-float/2addr": (0xC8, "12x"),
}
DEX_FORMAT_UNITS = {"10x": 1, "11x": 1, "12x": 1, "11n": 1, "10t": 1, "21t": 2, "22t": 2, "21h": 2,
                    "21c": 2, "22c": 2, "35c": 3}


def assemble_dex(lines, dex):
    """The code of `lines` in Dalvik assembly, one instruction or ":label" each, written as
    smali writes them ("invoke-virtual {v1, v0}, Lclass;->method", "if-eqz v0, :label"). Each
    method and field is named "Lclass;->name" and must be one `dex` refers to exactly once.
    Returns the code and the most registers a call in it passes."""
    refs, _, fields = dex_ids(dex)

    def index(table, name):
        found = [i for i, ref in enumerate(table) if ref == name]
        if len(found) != 1:
            raise ValueError(f"the dex file refers to {name} {len(found)} times, not once")
        return found[0]

    def register(text, limit):
        if not re.fullmatch(r"v\d+", text) or int(text[1:]) > limit:
            raise ValueError(f"{text} is not a register this instruction can name")
        return int(text[1:])

    parsed, labels, unit = [], {}, 0
    for line in lines:
        if line.startswith(":"):
            labels[line[1:]] = unit
            continue
        mnemonic, _, rest = line.partition(" ")
        opcode, form = DEX_ASSEMBLY[mnemonic]
        registers = []
        if rest.startswith("{"):
            inside, _, rest = rest[1:].partition("}")
            registers = [r.strip() for r in inside.split(",") if r.strip()]
        operands = registers + [a.strip() for a in rest.split(",") if a.strip()]
        parsed.append((unit, line, opcode, form, operands, len(registers)))
        unit += DEX_FORMAT_UNITS[form]

    code, outs = [], 0
    for at, line, opcode, form, operands, count in parsed:
        def target(text):
            offset = labels[text.lstrip(":")] - at
            if offset == 0:
                raise ValueError(f"{line} branches to itself")
            return offset

        if form == "10x":
            code += [opcode]
        elif form == "11x":
            code += [opcode | register(operands[0], 255) << 8]
        elif form == "12x":
            code += [opcode | register(operands[0], 15) << 8 | register(operands[1], 15) << 12]
        elif form == "11n":
            value = int(operands[1], 0)
            if not -8 <= value <= 7:
                raise ValueError(f"{line}: const/4 holds -8 to 7")
            code += [opcode | register(operands[0], 15) << 8 | (value & 0xF) << 12]
        elif form == "10t":
            offset = target(operands[0])
            if not -128 <= offset <= 127:
                raise ValueError(f"{line}: goto reaches 127 code units")
            code += [opcode | (offset & 0xFF) << 8]
        elif form == "21t":
            code += [opcode | register(operands[0], 255) << 8, target(operands[1]) & 0xFFFF]
        elif form == "22t":
            code += [opcode | register(operands[0], 15) << 8 | register(operands[1], 15) << 12,
                     target(operands[2]) & 0xFFFF]
        elif form == "21h":
            value = int(operands[1], 0)
            if value & 0xFFFF:
                raise ValueError(f"{line}: const/high16 holds only the high 16 bits")
            code += [opcode | register(operands[0], 255) << 8, value >> 16]
        elif form == "21c":
            code += [opcode | register(operands[0], 255) << 8, index(fields, operands[1])]
        elif form == "22c":
            code += [opcode | register(operands[0], 15) << 8 | register(operands[1], 15) << 12,
                     index(fields, operands[2])]
        elif form == "35c":
            if count > 5:
                raise ValueError(f"{line}: a call passes at most five registers")
            args = [register(r, 15) for r in operands[:count]] + [0] * (5 - count)
            outs = max(outs, count)
            code += [opcode | args[4] << 8 | count << 12, index(refs, operands[count]),
                     args[0] | args[1] << 4 | args[2] << 8 | args[3] << 12]
    return struct.pack(f"<{len(code)}H", *code), outs


def _method_index(refs, name):
    """The index of the method "Lclass;->name" a dex file refers to exactly once."""
    found = [i for i, ref in enumerate(refs) if ref == name]
    if len(found) != 1:
        raise ValueError(f"the dex file refers to {name} {len(found)} times, not once")
    return found[0]


def dex_callers(dex, target):
    """The methods a dex file defines that call the method `target` ("Lclass;->name")."""
    defined, refs = dex_methods(dex)
    indexes = [i for i, ref in enumerate(refs) if ref == target]
    if not indexes:
        return []
    needles = [struct.pack("<H", i) for i in indexes]

    def calls(code_off):
        count = struct.unpack_from("<I", dex, code_off + 12)[0]
        code = dex[code_off + 16:code_off + 16 + 2 * count]
        # Most methods never name the index: only those that do are decoded.
        if not any(needle in code for needle in needles):
            return False
        return any(op in DEX_INVOKES and struct.unpack_from("<H", dex, at + 2)[0] in indexes
                   for at, op in dex_instructions(dex, code_off))

    return sorted(method for method, codes in defined.items() for code_off, _ in codes if calls(code_off))


def jar_callers(jar, target):
    """The methods in a jar's or an APK's dex files that call the method `target`."""
    callers = set()
    with zipfile.ZipFile(io.BytesIO(jar)) as z:
        for name in z.namelist():
            if re.fullmatch(r"classes\d*\.dex", name):
                dex = z.read(name)
                if dex[:4] == b"dex\n":
                    callers.update(dex_callers(dex, target))
    return sorted(callers)


def edit_dex(dex, edits):
    """Applies {"Lclass;->method": edit, or a list of edits} to a dex file. An edit is
    ("return false", None) or ("return true", None), which makes a method that returns a
    boolean return that at once; ("skip call", "Lclass;->method"), which turns each call to
    that method, whose result is not used, into no-ops; or ("replace code", {"registers": n,
    "old": [...], "new": [...]}), which replaces a method whose code is exactly `old` with
    `new` (Dalvik assembly, see assemble_dex) in n registers, padded with no-ops to the same
    size; or ("replace call", {"after": a, "old": o, "new": n}), which makes the first call to
    the static method o after the first call to a a call to n, which takes and returns the same
    types (only the method the instruction names changes); or ("constant result", {"call":
    "Lclass;->method", "float": f}), which turns each call to that method, with the
    move-result that keeps the number it returns, into loading the float f (one const/high16
    holds) into the same register. "Lclass;->*" names every method of a class, for code whose
    method names the compiler makes up (lambdas). Returns the new file and the methods it
    changed. A method already edited, or not in this file, is not changed; one whose code is
    neither `old` nor `new` is refused."""
    defined, refs = dex_methods(dex)
    out = bytearray(dex)
    changed = []
    for pattern, kind, target in (
            (method, kind, target)
            for method, edit in edits.items()
            for kind, target in (edit if isinstance(edit, list) else [edit])):
        for method, code_off, shorty in (
                [(name, code_off, shorty) for name, codes in defined.items() if name.startswith(pattern[:-1])
                 for code_off, shorty in codes] if pattern.endswith("->*")
                else [(pattern, code_off, shorty) for code_off, shorty in defined.get(pattern, [])]):
            registers, ins, outs, tries = struct.unpack_from("<4H", dex, code_off)
            insns = code_off + 16
            if kind in ("return false", "return true"):
                if shorty[0] != "Z" or registers < 1:
                    raise ValueError(f"{method} does not return a boolean")
                # const/4 v0, 0 (or 1); return v0, over whole instructions, the rest of which
                # become no-ops so the verifier still reads valid code. What follows is never
                # reached.
                returned = b"\x12\x00\x0f\x00" if kind == "return false" else b"\x12\x10\x0f\x00"
                if bytes(out[insns:insns + 4]) == returned:
                    continue
                end = insns
                # A move-result left behind without its call would not verify, so it goes too.
                for at, op in dex_instructions(dex, code_off):
                    if end - insns >= 4 and op not in DEX_MOVE_RESULTS:
                        break
                    end = at + 2 * DEX_INSTRUCTION_UNITS[op]
                if end - insns < 4:
                    raise ValueError(f"{method} is too short to {kind}")
                out[insns:end] = returned + bytes(end - insns - 4)
                changed.append(method)
            elif kind == "skip call":
                instructions = list(dex_instructions(dex, code_off))
                for (at, op), following in zip(instructions, instructions[1:] + [(None, None)]):
                    if op not in DEX_INVOKES or refs[struct.unpack_from("<H", dex, at + 2)[0]] != target:
                        continue
                    if following[1] in DEX_MOVE_RESULTS:
                        raise ValueError(f"{method} uses the result of {target}")
                    out[at:at + 2 * DEX_INSTRUCTION_UNITS[op]] = bytes(2 * DEX_INSTRUCTION_UNITS[op])
                    changed.append(method)
            elif kind == "replace code":
                (count,) = struct.unpack_from("<I", dex, code_off + 12)
                current = bytes(out[insns:insns + 2 * count])
                new, new_outs = assemble_dex(target["new"], dex)
                if len(new) > 2 * count:
                    raise ValueError(f"the code that replaces {method} is longer than the method")
                new += bytes(2 * count - len(new))
                if current == new and registers == target["registers"]:
                    continue
                old, _ = assemble_dex(target["old"], dex)
                # A try block names instructions by their address, which new code moves.
                if tries or current != old:
                    raise ValueError(f"{method} is not the code this edit replaces: the app was "
                                     "built from other sources, and the edit must be written for them")
                if target["registers"] < ins:
                    raise ValueError(f"{method} takes {ins} registers of arguments")
                struct.pack_into("<HHH", out, code_off, target["registers"], ins, max(outs, new_outs))
                out[insns:insns + 2 * count] = new
                changed.append(method)
            elif kind == "replace call":
                old_index, new_index = (_method_index(refs, target[k]) for k in ("old", "new"))
                method_shorty = dex_ids(dex)[1]
                if method_shorty[old_index] != method_shorty[new_index]:
                    raise ValueError(f"{target['new']} takes or returns other types than {target['old']}")
                calls = [(at, refs[struct.unpack_from("<H", dex, at + 2)[0]])
                         for at, op in dex_instructions(dex, code_off) if op in DEX_INVOKES]
                after = next((i for i, (_, ref) in enumerate(calls) if ref == target["after"]), None)
                found = next(((at, ref) for at, ref in calls[after + 1:]
                              if ref in (target["old"], target["new"])), None) if after is not None else None
                if found is None:
                    raise ValueError(f"{method} calls neither {target['old']} nor {target['new']} after "
                                     f"{target['after']}: it was built from other sources, and the edit "
                                     "must be written for them")
                at, ref = found
                if ref == target["new"]:
                    continue
                if out[at] != 0x71:
                    raise ValueError(f"{method} calls {target['old']} other than as a static method")
                struct.pack_into("<H", out, at + 2, new_index)
                changed.append(method)
            elif kind == "constant result":
                (bits,) = struct.unpack("<I", struct.pack("<f", target["float"]))
                if bits & 0xFFFF:
                    raise ValueError(f"const/high16 does not hold {target['float']}")
                instructions = list(dex_instructions(dex, code_off))
                for (at, op), (result, following) in zip(instructions, instructions[1:] + [(None, None)]):
                    if op not in DEX_INVOKES or refs[struct.unpack_from("<H", dex, at + 2)[0]] != target["call"]:
                        continue
                    if following != 0x0A:
                        raise ValueError(f"{method} does not keep the number {target['call']} returns")
                    # const/high16 over the call's first two code units, in the register the
                    # move-result named; the call's third unit and the move-result become no-ops.
                    units = DEX_INSTRUCTION_UNITS[op] + 1
                    out[at:at + 2 * units] = (struct.pack("<HH", 0x15 | dex[result + 1] << 8, bits >> 16)
                                              + bytes(2 * (units - 2)))
                    changed.append(method)
            else:
                raise ValueError(f"unknown dex edit {kind}")
    if changed:
        out[12:32] = hashlib.sha1(bytes(out[32:])).digest()
        out[8:12] = struct.pack("<I", zlib.adler32(bytes(out[12:])))
    return bytes(out), changed


def edit_apk(data, name, code=None, controllers=None, dimensions=None, theme_attributes=None, keys=None):
    """An APK with `code` edited in its dex files (see edit_dex), the preference elements
    whose controller `controllers` names removed from its compiled XML ({xml: [controller]}),
    the preference elements whose key `keys` names removed with everything inside them ({xml:
    [key]}), the dimensions and booleans `dimensions` names set in its compiled XML ({xml: [(element,
    attribute, value)]}, see set_xml_dimensions), and the attributes `theme_attributes` names
    taken from the theme ({xml: [(element, attribute name)]}, see set_xml_theme_attributes).
    Prints each change; returns the APK as it was when nothing changed."""
    replacements = {}
    with zipfile.ZipFile(io.BytesIO(data)) as apk:
        files = set(apk.namelist())
        for dex in (sorted(f for f in files if re.fullmatch(r"classes\d*\.dex", f)) if code else []):
            content = apk.read(dex)
            if content[:4] != b"dex\n":
                continue
            edited, changed = edit_dex(content, code)
            for method in changed:
                print(f"editing {method} in {name}:{dex}", flush=True)
            if changed:
                replacements[dex] = edited
        for xml, removed in (controllers or {}).items():
            if xml not in files:
                continue
            edited, removed_controllers = remove_xml_elements(apk.read(xml), "controller", set(removed))
            for controller in removed_controllers:
                print(f"removing {controller} from {name}:{xml}", flush=True)
            if removed_controllers:
                replacements[xml] = edited
        for xml, removed in (keys or {}).items():
            if xml not in files:
                continue
            edited, removed_keys = remove_xml_elements(replacements.get(xml) or apk.read(xml), "key", set(removed))
            for key in removed_keys:
                print(f"removing the preference {key} from {name}:{xml}", flush=True)
            if removed_keys:
                replacements[xml] = edited
        for xml, edits in (dimensions or {}).items():
            if xml not in files:
                continue
            edited, changed = set_xml_dimensions(replacements.get(xml) or apk.read(xml), edits)
            if changed:
                for element, attribute, dp in edits:
                    print(f"setting {element} attribute {attribute:#x} to {xml_value_text(dp)} in {name}:{xml}",
                          flush=True)
                replacements[xml] = edited
        for xml, edits in (theme_attributes or {}).items():
            if xml not in files:
                continue
            edited, changed = set_xml_theme_attributes(replacements.get(xml) or apk.read(xml), edits)
            if changed:
                for element, attribute in edits:
                    print(f"setting {element} attribute {attribute} to ?attr/{attribute} in {name}:{xml}",
                          flush=True)
                replacements[xml] = edited
        if not replacements:
            return data
        out = io.BytesIO()
        # Each entry keeps its compression; signing aligns the stored ones again and replaces
        # the signature this edit invalidates.
        with zipfile.ZipFile(out, "w") as edited_apk:
            for info in apk.infolist():
                edited_apk.writestr(info, replacements.get(info.filename) or apk.read(info))
    return out.getvalue()


def edit_settings_apk(data, name, bluetooth=False):
    """Settings.apk without the preferences, and the code, that need the Bluetooth service, when
    the image has no Bluetooth HAL (`bluetooth` false), without the calls into apps the image
    leaves out (SETTINGS_CODE_WITHOUT_REMOVED_APPS),
    without the Display page's brightness rows (SETTINGS_PREFERENCES_WITHOUT_BRIGHTNESS), and
    with its pages' large titles opening expanded or folded as the Settings overlay's theme
    says (SETTINGS_TITLE_EXPANDED). Its home list keeps Android's own freeform padding
    (SETTINGS_FREEFORM_WINDOW), and its other pages get the same room below their last row
    (SETTINGS_LIST_END, SETTINGS_CODE_LIST_END)."""
    if bluetooth:
        code = {**SETTINGS_CODE_WITHOUT_REMOVED_APPS, **SETTINGS_CODE_LIST_END}
        controllers = {}
    else:
        code, controllers = SETTINGS_CODE, SETTINGS_CONTROLLERS_WITHOUT_BLUETOOTH
    return edit_apk(data, name, code=code, controllers=controllers,
                    dimensions=SETTINGS_LIST_END, theme_attributes=SETTINGS_TITLE_EXPANDED,
                    keys=SETTINGS_PREFERENCES_WITHOUT_BRIGHTNESS)


# System apps that started at every boot to find they had nothing to do, and then stayed as
# cached processes until the activity manager needed the room: each answered BOOT_COMPLETED
# with a receiver of its own. Their receivers for the boot go from their manifests; the apps
# stay, and start as before when the user or another app opens them.
# - DynamicSystemInstallationService (com.android.dynsystem, two processes, 4.5 MiB of PSS
#   each in an image test): its receiver starts its service at boot only to post a
#   notification while a Dynamic System Update image (a GSI booted from /data) is running, and
#   the service stops itself otherwise. DSA boots its own image from the host and has no
#   SystemUI to show that notification. Developer options' DSU loader still starts the app.
# - DeviceDiagnostics (com.android.devicediagnostics, 4.7 MiB): the trade-in diagnostics a
#   phone runs for a store before resale (screen, touch, battery and attestation checks). Its
#   receiver resumes a trade-in evaluation after a reboot; a PC's VM is never traded in. The
#   app and its status provider stay for Settings' entry.
# - Traceur (com.android.traceur, System Tracing in developer options): its receiver only
#   restores a trace that was running before the reboot. Opening System Tracing, or its
#   quick setting, starts the app as before.
BOOT_RECEIVER_FREE_APKS = ["/DynamicSystemInstallationService.apk", "/DeviceDiagnostics.apk", "/Traceur.apk"]
# System apps a phone has that open only from Settings, so no launcher lists them: System
# Tracing (Traceur, in developer options) and the Android logo (EasterEgg, opened by tapping
# the Android version in About). check-image.py refuses an image without them.
SETTINGS_ONLY_APKS = ["SYSTEM/app/Traceur/Traceur.apk", "SYSTEM/app/EasterEgg/EasterEgg.apk"]
BOOT_ACTIONS = {"android.intent.action.BOOT_COMPLETED", "android.intent.action.LOCKED_BOOT_COMPLETED"}


def _xml_element(axml, offset, header_size, strings):
    """The tag of the compiled XML start element at `offset`, and its attributes that hold a
    string, by name (in any namespace)."""
    _, name, attribute_start, attribute_size, attribute_count = struct.unpack_from(
        "<IIHHH", axml, offset + header_size)
    attributes = {}
    for i in range(attribute_count):
        at = offset + header_size + attribute_start + i * attribute_size
        _, attribute, raw, _, _, data_type, data = struct.unpack_from("<IIIHBBI", axml, at)
        index = raw if raw != XML_NO_INDEX else (data if data_type == XML_TYPE_STRING else None)
        if index is not None:
            attributes[strings[attribute]] = strings[index]
    return strings[name], attributes


def remove_boot_receivers(axml):
    """Removes from a compiled manifest each <receiver> whose intent filters name only the boot
    actions (BOOT_ACTIONS), with everything inside it. A receiver that also answers another
    action stays. Returns the new manifest and the names of the receivers it removed."""
    file_type, file_header, _ = struct.unpack_from("<HHI", axml, 0)
    if file_type != XML_FILE:
        raise ValueError("not a compiled Android XML file")
    strings = []
    kept = [axml[:file_header]]
    removed = []
    receiver = None
    offset = file_header
    while offset < len(axml):
        chunk_type, header_size, size = struct.unpack_from("<HHI", axml, offset)
        chunk = axml[offset:offset + size]
        offset += size
        if chunk_type == XML_STRING_POOL:
            strings = xml_strings(axml, offset - size)
        if receiver is None:
            if chunk_type == XML_START_ELEMENT:
                tag, attributes = _xml_element(axml, offset - size, header_size, strings)
                if tag == "receiver":
                    receiver = {"chunks": [chunk], "depth": 1, "name": attributes.get("name"), "actions": set()}
                    continue
            kept.append(chunk)
            continue
        receiver["chunks"].append(chunk)
        if chunk_type == XML_START_ELEMENT:
            receiver["depth"] += 1
            tag, attributes = _xml_element(axml, offset - size, header_size, strings)
            if tag == "action" and "name" in attributes:
                receiver["actions"].add(attributes["name"])
        elif chunk_type == XML_END_ELEMENT:
            receiver["depth"] -= 1
            if receiver["depth"] == 0:
                if receiver["actions"] and receiver["actions"] <= BOOT_ACTIONS:
                    removed.append(receiver["name"])
                else:
                    kept += receiver["chunks"]
                receiver = None
    result = b"".join(kept)
    return result[:4] + struct.pack("<I", len(result)) + result[8:], removed


def edit_boot_receivers(data, name):
    """An APK without the receivers that only start it at boot (remove_boot_receivers). Prints
    each one; returns the APK as it was when it has none."""
    with zipfile.ZipFile(io.BytesIO(data)) as apk:
        manifest, removed = remove_boot_receivers(apk.read("AndroidManifest.xml"))
        if not removed:
            return data
        for receiver in removed:
            print(f"removing the boot receiver {receiver} from {name}", flush=True)
        out = io.BytesIO()
        # Each entry keeps its compression; signing aligns the stored ones again.
        with zipfile.ZipFile(out, "w") as edited_apk:
            for info in apk.infolist():
                edited_apk.writestr(info, manifest if info.filename == "AndroidManifest.xml" else apk.read(info))
    return out.getvalue()


def boot_receivers_left(data):
    """The receivers of an APK that only start it at boot."""
    with zipfile.ZipFile(io.BytesIO(data)) as apk:
        return remove_boot_receivers(apk.read("AndroidManifest.xml"))[1]


ZIP_ALIGNMENT_EXTRA = 0xD935  # zipalign's alignment extra field: a 16-bit alignment, then padding


def aligned_zip(data, alignment=4, store_dex=False):
    """The zip `data` with the data of each stored member starting at a multiple of
    `alignment` bytes, as zipalign leaves it. ART maps a jar's stored dex files straight from
    the file only when they are aligned, and otherwise copies them into memory: 20 MiB of
    system_server's for services.jar. Members keep their order, names, dates and compression,
    except that with `store_dex` the dex files (classes*.dex) are stored uncompressed."""
    out = io.BytesIO()
    with zipfile.ZipFile(io.BytesIO(data)) as source, zipfile.ZipFile(out, "w") as aligned:
        for info in source.infolist():
            member = zipfile.ZipInfo(info.filename, info.date_time)
            member.compress_type = info.compress_type
            if store_dex and re.fullmatch(r"classes\d*\.dex", info.filename):
                member.compress_type = zipfile.ZIP_STORED
            member.external_attr = info.external_attr
            member.create_system = info.create_system
            if member.compress_type == zipfile.ZIP_STORED:
                # The local header is 30 bytes, then the name and the extra field.
                start = out.tell() + 30 + len(info.filename.encode("utf-8")) + 6
                padding = -start % alignment
                member.extra = struct.pack("<HHH", ZIP_ALIGNMENT_EXTRA, 2 + padding, alignment) + bytes(padding)
            aligned.writestr(member, source.read(info))
    return out.getvalue()


def zip_misaligned(data, alignment=4):
    """The stored dex files (classes*.dex) of the zip `data` whose data does not start at a
    multiple of `alignment` bytes."""
    found = []
    with zipfile.ZipFile(io.BytesIO(data)) as z:
        for info in z.infolist():
            if info.compress_type != zipfile.ZIP_STORED or not re.fullmatch(r"classes\d*\.dex", info.filename):
                continue
            name_length, extra_length = struct.unpack_from("<HH", data, info.header_offset + 26)
            if (info.header_offset + 30 + name_length + extra_length) % alignment:
                found.append(info.filename)
    return found


def edit_services_jar(data, name):
    """services.jar with InsetsPolicy giving a freeform window its status bar inset
    (SERVICES_INSETS_CODE), the package manager taking every 64-bit ABI the guest lists for
    a multiArch app (SERVICES_ABI_CODE) and the WebView zygote starting with the first renderer
    rather than at boot (SERVICES_WEBVIEW_ZYGOTE_CODE), its stored dex files aligned again.
    Returns the jar as it was when it already has the edits."""
    edited = edit_apk(data, name, code=SERVICES_CODE)
    return data if edited is data else aligned_zip(edited)


def image_services_jar(data):
    """A jar of the framework build (services.jar, framework.jar) as the image carries it: its
    dex files stored and aligned, as the published build stores them, so a process maps them
    from the file. The services build makes no odex, and a build without dexpreopt compresses a
    jar's dex files; make-image.py compiles services.jar itself (EDITED_JARS), and the boot images
    again for framework.jar (rebuild_boot_images). services.jar needs no dex edit: the patches it
    is built with make the changes SERVICES_CODE makes to the published build's."""
    return aligned_zip(data, store_dex=True)


def edit_permission_controller_apk(data, name):
    """PermissionController.apk with the room Settings' lists keep below their last row. Its
    cards are SettingsLib's own as dsa/apps patches them (SOURCE_OWNED_SETTINGSLIB)."""
    return edit_apk(data, name, dimensions=permission_controller_edits())


def permission_controller_edits():
    """The compiled XML edits PermissionController.apk gets: the room below the last row of
    its lists, as Settings' have it."""
    return dict(PERMISSION_CONTROLLER_LIST_END)


# Properties the vendor and odm build.prop files may not set. init reads those two files as
# vendor_init, and the platform's policy gives vendor_init no right to set these: each line
# was refused, and logged as a denial, on every boot. The system build.prop sets them, and the
# product one too for the key attestation property, which only init and a few system services
# may set. adbd's listening address and the USB configuration are the system's to set too.
VENDOR_FORBIDDEN_PROPS = {*USER_PROPS, *ADB_PROPS, "sys.use_memfd", *SERVICE_PROPS,
                          *KEY_ATTESTATION_PROPS}
VENDOR_PROP_FILES = {"VENDOR/build.prop", "ODM/etc/build.prop"}

# The build's own fingerprint is AOSP's, and it stays the same however often DSA's image
# changes. PackageManager keys its parsed package cache, its compiled code and its upgrade
# handling on the fingerprints of the partitions, so with the same fingerprint it went on
# using what it had parsed from the agent the image had before: the input method's metadata
# pointed at a resource the new agent had moved, the input method failed to load, and
# permissions the new agent asks for were never granted. Each image adds a tag of its own
# content to the incremental version, which every fingerprint carries, so a new image is an
# upgrade, as an over-the-air update is.
FINGERPRINT_KEY = re.compile(r"^ro\.(?:[a-z_]+\.)?build\.fingerprint$")
INCREMENTAL_KEY = re.compile(r"^ro\.(?:[a-z_]+\.)?build\.version\.incremental$")


def image_build_tag(payloads):
    """Returns the tag that names one image's content: a digest of the files DSA adds to the
    image and of the files in this folder that say how the image is made."""
    h = hashlib.sha256()
    for payload in payloads:
        h.update(hashlib.sha256(payload or b"").digest())
    for path in sorted(p for p in HERE.rglob("*") if p.is_file() and "__pycache__" not in p.parts):
        h.update(path.relative_to(HERE).as_posix().encode() + b"\0")
        h.update(hashlib.sha256(path.read_bytes()).digest())
    return "dsa" + h.hexdigest()[:12]


def tag_build_version(key, value, build_tag):
    """Returns a build property's value with `build_tag` added to its incremental version."""
    if INCREMENTAL_KEY.match(key):
        return f"{value}.{build_tag}"
    if FINGERPRINT_KEY.match(key) and ":" in value:
        # brand/product/device:release/id/incremental:type/tags
        head, tail = value.rsplit(":", 1)
        return f"{head}.{build_tag}:{tail}"
    return value


# The device identity the image reports instead of Cuttlefish's. At each boot the host hands
# the guest a property file in the boot's initrd with the computer's manufacturer, brand,
# model, model name and chip, and what the user changed in the settings; first stage init
# keeps it for the second stage at RAMDISK_PROP, and the product build.prop, which init reads
# last, ends with imports that take the identity properties from it. The device and product
# name follow the architecture (use_arch): dsa_x86_64 or dsa_arm64.
IDENTITY = {
    "brand": "DSA",
    "manufacturer": "thisisthepy",
    "model": "Desktop Subsystem for Android",
    "device": "dsa_x86_64",
    "name": "dsa_x86_64",
}
# Large-screen layouts without keeping phone apps out: apps pick their layout from the
# window's size, and AOSP's tablet configurations use this value.
CHARACTERISTICS = "tablet"
BUILD_TYPE = "user"
PRODUCT_KEY = re.compile(r"^ro\.product\.(?:([a-z_]+)\.)?(brand|manufacturer|model|device|name)$")
RAMDISK_PROP = "/second_stage_resources/system/etc/ramdisk/build.prop"
IDENTITY_PARTITIONS = ["system", "system_ext", "vendor", "product", "odm", "vendor_dlkm",
                       "odm_dlkm", "system_dlkm"]
IDENTITY_IMPORTS = [
    "ro.product.*",
    "ro.build.characteristics",
    "ro.build.product",
    "ro.build.flavor",
    "ro.build.description",
    "ro.build.fingerprint",
    *(f"ro.{p}.build.fingerprint" for p in IDENTITY_PARTITIONS),
    # Build.SOC_MANUFACTURER and Build.SOC_MODEL: the computer's CPU.
    "ro.soc.*",
]
# Read only for DSA's identity, not for the rest of what edit_props sets: the dlkm partitions'
# files and the generic ramdisk's, which first stage init hands the second stage.
IDENTITY_PROP_FILES = {
    "VENDOR_DLKM/etc/build.prop",
    "ODM_DLKM/etc/build.prop",
    "SYSTEM_DLKM/etc/build.prop",
    "INIT_BOOT/RAMDISK/system/etc/ramdisk/build.prop",
    "BOOT/RAMDISK/system/etc/ramdisk/build.prop",
}
PRODUCT_PROP_FILE = "PRODUCT/etc/build.prop"


def identity_value(key, value):
    """Returns a build property's value with DSA's device identity in place of the build's."""
    m = PRODUCT_KEY.match(key)
    if m:
        return IDENTITY[m.group(2)]
    if key == "ro.build.characteristics":
        return CHARACTERISTICS
    if key == "ro.build.product":
        return IDENTITY["device"]
    if key == "ro.build.flavor":
        return f"{IDENTITY['name']}-{BUILD_TYPE}"
    if key == "ro.build.description":
        # flavor release id incremental tags
        words = value.split(" ")
        return " ".join([f"{IDENTITY['name']}-{BUILD_TYPE}", *words[1:]])
    if key == "ro.build.display.id":
        # A user build shows only the build ID; Cuttlefish's says its flavor first.
        words = value.split(" ")
        return words[2] if len(words) >= 3 and "-" in words[0] else value
    if FINGERPRINT_KEY.match(key) and value.count(":") == 2 and value.count("/") == 5:
        # brand/name/device:release/id/incremental:type/tags
        _, build, kind = value.split(":")
        tags = kind.split("/", 1)[1]
        return f"{IDENTITY['brand']}/{IDENTITY['name']}/{IDENTITY['device']}:{build}:{BUILD_TYPE}/{tags}"
    return value


def edit_identity(text, build_tag=None):
    """Returns a property file with DSA's device identity, and with `build_tag` in its
    incremental version and fingerprints."""
    out = []
    for line in text.splitlines():
        if "=" in line and not line.startswith("#"):
            key, value = line.split("=", 1)
            value = identity_value(key, value)
            if build_tag:
                value = tag_build_version(key, value, build_tag)
            line = f"{key}={value}"
        out.append(line)
    return "\n".join(out) + "\n"


def identity_imports(text):
    """Returns the product build.prop ending with the imports that let the host's property
    file, when the boot carries one, replace the identity of every partition."""
    lines = text.splitlines()
    if not any(line.startswith("ro.build.characteristics=") for line in lines):
        lines.append(f"ro.build.characteristics={CHARACTERISTICS}")
    lines.append("# The device identity chosen in DSA's settings, when the boot carries one.")
    lines += [f"import {RAMDISK_PROP} {key}" for key in IDENTITY_IMPORTS]
    return "\n".join(lines) + "\n"


def image_identity(system_props):
    """The parts of the image's fingerprint a user does not choose, for image.json."""
    props = dict(line.split("=", 1) for line in system_props.splitlines()
                 if "=" in line and not line.startswith("#"))
    return {
        "release": props.get("ro.build.version.release_or_codename") or props.get("ro.build.version.release", ""),
        "id": props.get("ro.build.id", ""),
        "incremental": props.get("ro.build.version.incremental", ""),
        "tags": props.get("ro.build.tags", "release-keys"),
    }


def edit_props(text, codec2=False, vendor=False, build_tag=None, product=False, network=False):
    """Returns a build.prop with DSA's properties and device identity. With `vendor`, it is one
    init reads as vendor_init, which gets only the properties vendor_init may set. With
    `build_tag`, the incremental version and the fingerprints carry it. With `product`, it ends
    with the imports of the identity the user chose. With `network`, it is the vendor build.prop
    that chooses how the VM's network adapter reaches Android (NETWORK_PROPS)."""
    props_to_apply = {**USER_PROPS, **ADB_PROPS, **GRAPHICS_PROPS, **MEMORY_PROPS, **SERVICE_PROPS,
                      **LOADER_PROPS, **FRP_PROPS, **KEY_ATTESTATION_PROPS,
                      **LOG_PROPS, **(CODEC2_PROPS if codec2 else {}), **(NETWORK_PROPS if network else {})}
    if vendor:
        props_to_apply = {k: v for k, v in props_to_apply.items() if k not in VENDOR_FORBIDDEN_PROPS}
    out = []
    for line in text.splitlines():
        key = line.split("=", 1)[0]
        if (key in props_to_apply or key in DROPPED_PROPS or key in BOOT_SET_PROPS
                or (vendor and key in VENDOR_FORBIDDEN_PROPS)):
            continue
        if key.endswith("build.type"):
            line = f"{key}=user"
        if "=" in line and not line.startswith("#"):
            value = identity_value(key, line.split("=", 1)[1])
            if build_tag:
                value = tag_build_version(key, value, build_tag)
            line = f"{key}={value}"
        out.append(line)
    out += [f"{k}={v}" for k, v in props_to_apply.items()]
    text = "\n".join(out) + "\n"
    return identity_imports(text) if product else text


# The network. The host attaches one Hyper-V synthetic adapter (hv_netvsc), eth0, to a NAT
# network it makes for the VM, or to the LAN in advanced networking. Android shows it as
# Wi-Fi, the way Cuttlefish shows its virtio adapter: Cuttlefish's setup_wifi renames eth0
# to buried_eth0 and puts a virt_wifi link, wlan0, on top, which the Wi-Fi HAL and
# wpa_supplicant see as a radio joined to the open network "VirtWifi". Apps then get an
# unmetered Wi-Fi network that NetworkMonitor validates, and ConnectivityManager reports it
# and each change of it. The address, the route and the DNS servers come by DHCP from the
# host (Android's IpClient asks), so nothing here is static: a host network change reaches
# the guest through its next lease. While the host answers DNS, the daemon's stub takes every
# query sent to those servers and the host's own resolver answers it (dns_problems), so the
# host's hosts file, VPN and DNS filters apply; the DHCP servers are the fallback while it does
# not. Cuttlefish's rename_eth0 would hand eth0 to the radio as rmnet0, and DSA has no
# modem, so it is turned off. setup_wifi derives wlan0's MAC address from the boot property
# wifi_mac_prefix, a number it fails without (see kernel_cmdline).
NETWORK_PROPS_FILE = "VENDOR/build.prop"
NETWORK_INTERFACE = "eth0"
NETWORK_PROPS = {
    "ro.vendor.wifi_impl": "virt_wifi",
    "ro.vendor.virtwifi.port": NETWORK_INTERFACE,
    "ro.vendor.disable_rename_eth0": "1",
}
WIFI_MAC_PREFIX = "5554"
# setup_wifi and its init service ship in Cuttlefish's Wi-Fi APEX, not in /vendor/bin, with
# their SELinux label (setup_wifi_exec) in the vendor policy.
SETUP_WIFI_APEX = "VENDOR/apex/com.google.cf.wifi.apex"
SETUP_WIFI_SERVICE = b"/bin/setup_wifi --interface=${ro.vendor.virtwifi.port}"
# Kernel command line arguments that would give the guest a static address in place of DHCP.
STATIC_NETWORK_ARGS = ["androidboot.auto_eth_guest_addr=", "ip="]


def network_problems(names, read, cmdline):
    """What keeps the guest from reaching the network through DHCP and DNS from the host, as
    lines for check-image.py. `names` lists the target files, `read` returns one's bytes and
    `cmdline` is the image's kernel command line."""
    problems = []
    if NETWORK_PROPS_FILE not in names:
        problems.append(f"{NETWORK_PROPS_FILE} is missing, so nothing turns the network adapter into Wi-Fi")
    else:
        props = {}
        for line in read(NETWORK_PROPS_FILE).decode(errors="replace").splitlines():
            if "=" in line and not line.startswith("#"):
                key, value = line.split("=", 1)
                props[key.strip()] = value.strip()
        for key, value in NETWORK_PROPS.items():
            if props.get(key) != value:
                problems.append(f"{NETWORK_PROPS_FILE} sets {key} to {props.get(key)!r}, not {value!r}, so "
                                "Android does not show the VM's network adapter as Wi-Fi")
        for key in props:
            if key.startswith("net.dns") or key.startswith("ro.vendor.net.dns"):
                problems.append(f"{NETWORK_PROPS_FILE} pins the DNS server ({key}); the guest must use the "
                                "servers DHCP gives it")
    if SETUP_WIFI_APEX not in names:
        problems.append(f"{SETUP_WIFI_APEX} is missing, so nothing makes eth0 into wlan0 and apps have no network")
    else:
        payload = zipfile.ZipFile(io.BytesIO(read(SETUP_WIFI_APEX))).read("apex_payload.img")
        if SETUP_WIFI_SERVICE not in payload:
            problems.append(f"{SETUP_WIFI_APEX} has no setup_wifi service on ro.vendor.virtwifi.port, so "
                            "eth0 never becomes wlan0 and apps have no network")
    if not any(name.startswith("VENDOR/etc/init/") and b"setup_wifi" in read(name)
               for name in names if name.endswith(".rc") and name.startswith("VENDOR/etc/init/")):
        problems.append("no vendor init script starts setup_wifi")
    if f"androidboot.wifi_mac_prefix={WIFI_MAC_PREFIX}" not in cmdline.split():
        problems.append("the kernel command line has no androidboot.wifi_mac_prefix, and setup_wifi "
                        "exits without it")
    for arg in STATIC_NETWORK_ARGS:
        if any(part.startswith(arg) for part in cmdline.split()):
            problems.append(f"the kernel command line sets {arg}, a static address in place of DHCP")
    return problems


def key_attestation_problems(names, read):
    """What would make keystore2 refuse every key an app asks to have attested, as lines for
    check-image.py: a build.prop that leaves attestation to remote key provisioning alone, or a
    product build.prop, the one init reads last, that does not say otherwise
    (KEY_ATTESTATION_PROPS). `names` lists the target files and `read` returns one's bytes."""
    problems = []
    for key, value in KEY_ATTESTATION_PROPS.items():
        for name in sorted(PROP_FILES | IDENTITY_PROP_FILES):
            if name not in names:
                continue
            for line in read(name).decode(errors="replace").splitlines():
                if line.startswith(f"{key}=") and line.split("=", 1)[1].strip() != value:
                    problems.append(f"{name} sets {line.strip()}, so every key an app asks to have "
                                    "attested waits for a provisioning server that never gives DSA keys, "
                                    "and fails")
        if PRODUCT_PROP_FILE not in names:
            problems.append(f"{PRODUCT_PROP_FILE} is missing, so nothing sets {key}={value}")
            continue
        last = [line.split("=", 1)[1].strip()
                for line in read(PRODUCT_PROP_FILE).decode(errors="replace").splitlines()
                if line.startswith(f"{key}=")]
        if not last or last[-1] != value:
            problems.append(f"{PRODUCT_PROP_FILE}, the build.prop init reads last, does not set {key}={value}, "
                            "so keys an app asks to have attested are not attested with KeyMint's batch key")
    return problems


# Wi-Fi's init script makes a kernel trace instance when boot completes, for WifiService to
# record connection attempts into. Its wlan0 is a virt_wifi link with nothing to trace for a
# desktop user, and on Hyper-V each of its tracefs writes takes up to two seconds of kernel time. At
# the same moment lmkd attaches its BPF memory event programs to tracepoints, which waits
# behind those writes, inside the two seconds its watchdog gives its main loop. When the
# watchdog fires it kills the process lmkd last saw with the highest oom_score_adj, and lmkd
# has not yet read the update that made the app the user just opened a foreground one.
WIFI_RC = "SYSTEM/etc/init/wifi.rc"
WIFI_TRACING_TRIGGER = "on property:sys.boot_completed=1 && property:sys.wifitracing.started=0"


def edit_wifi_rc(text):
    """Returns Wi-Fi's init script without the section that sets up its trace instance."""
    out = []
    skipping = False
    found = False
    for line in text.splitlines(keepends=True):
        if line.strip() == WIFI_TRACING_TRIGGER:
            skipping = found = True
            continue
        # An rc section runs until the next line that starts another one at column 0.
        if skipping and line[:1] not in ("", " ", "\t", "\n", "\r", "#"):
            skipping = False
        if not skipping:
            out.append(line)
    if not found:
        raise ValueError(f"{WIFI_RC} has no '{WIFI_TRACING_TRIGGER}' section; check how this build "
                         "sets up the Wi-Fi trace instance before making the image")
    return "".join(out)


# A new /data made small (dsa-channeld --data-template, dsa-channeld.rc): an 8 GiB ext4 the
# guest lays on a wiped /data partition when the host gives its numbers for /data, so fs_mgr
# mounts it instead of formatting the whole partition, as large as the host volume; the guest's
# kernel grows it as it fills. It is made as fs_mgr's format_ext4 makes /data (fs_mgr_format.cpp):
# this build's mke2fs with its mke2fs.conf (which Android 16 and 17 share), "-t ext4 -b 4096",
# and "-I 512" because fstab.dsa's /data entry has quota (project IDs need the wider inodes),
# then e2fsdroid -e -a /data with the image's file contexts. On top: 8 GiB, a 128 MiB journal
# (mke2fs's default for 8 GiB, and the size a /data grown to any size keeps), inode tables left
# for the kernel (lazy_itable_init, which /data's noinit_itable keeps unwritten), and a fixed
# UUID and hash seed so the image is the same for the same build; the guest gives each install a
# UUID of its own as it lays it. img2simg makes it sparse: about a megabyte of blocks and the
# journal's zeros as one fill.
DATA_TEMPLATE = "VENDOR/etc/dsa/userdata-8g.img"
DATA_TEMPLATE_FS_CONFIG = "vendor/etc/dsa/userdata-8g.img 0 0 644 capabilities=0x0"
DATA_TEMPLATE_BYTES = 8 << 30
DATA_TEMPLATE_JOURNAL_MIB = 128
DATA_TEMPLATE_UUID = "d5a0da7a-d5a0-4d5a-8d5a-00000000da7a"
DATA_TEMPLATE_HASH_SEED = "d5a0da7a-d5a0-4d5a-8d5a-0000000005ed"
DATA_TEMPLATE_MKE2FS_CONF = "SYSTEM/etc/mke2fs.conf"


def data_template_commands(otatools, conf, file_contexts, raw, sparse):
    """The commands that make the /data template (DATA_TEMPLATE) in `sparse`, through the raw
    image `raw`, with otatools' tools, the mke2fs.conf `conf` and the file contexts
    `file_contexts`, each with the environment variables it needs."""
    tools = Path(otatools) / "bin"
    return [
        ([tools / "mke2fs", "-t", "ext4", "-b", "4096", "-I", "512",
          "-J", f"size={DATA_TEMPLATE_JOURNAL_MIB}",
          "-E", f"lazy_itable_init=1,hash_seed={DATA_TEMPLATE_HASH_SEED}",
          "-U", DATA_TEMPLATE_UUID, "-F", raw, str(DATA_TEMPLATE_BYTES // 4096)],
         {"MKE2FS_CONFIG": str(conf)}),
        ([tools / "e2fsdroid", "-e", "-a", "/data", "-S", file_contexts, raw], {}),
        ([tools / "img2simg", raw, sparse], {}),
    ]


def make_data_template(otatools, conf, file_contexts):
    """The /data template (DATA_TEMPLATE), made with otatools from this build's mke2fs.conf
    `conf` and its compiled file contexts `file_contexts`, as sparse image bytes."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        (tmp / "mke2fs.conf").write_bytes(conf)
        (tmp / "file_contexts.bin").write_bytes(file_contexts)
        raw, sparse = tmp / "userdata.raw", tmp / "userdata.img"
        with open(raw, "wb") as f:
            f.truncate(DATA_TEMPLATE_BYTES)
        for cmd, env in data_template_commands(otatools, tmp / "mke2fs.conf", tmp / "file_contexts.bin",
                                               raw, sparse):
            Path(cmd[0]).chmod(0o755)
            run(*cmd, env={**os.environ, **env})
        return sparse.read_bytes()


PROP_FILES = {
    "SYSTEM/build.prop",
    "VENDOR/build.prop",
    "PRODUCT/etc/build.prop",
    "SYSTEM_EXT/etc/build.prop",
    "ODM/etc/build.prop",
    "VENDOR_BOOT/RAMDISK/prop.default",
}

FSTAB_DIRS = {
    "VENDOR/etc/": "META/vendor_filesystem_config.txt",
    "VENDOR_BOOT/RAMDISK/first_stage_ramdisk/system/etc/": "META/vendor_boot_filesystem_config.txt",
}

# The host's direct-mapped mode (off by default): the host attaches the system disk and the
# add-on disk as persistent memory, Hyper-V's virtual persistent memory or virtio-pmem, and the
# guest mounts the read-only partitions with DAX, so each file is read straight from the host's
# mapping of the image and the guest keeps no page cache of it. The host names this table
# (androidboot.fstab_suffix) and the persistent memory's platform devices as boot devices on
# such a boot only. It differs from fstab.dsa in the logical partitions alone: they mount with
# dax=always, and without dm-verity, which cannot pass DAX through (device-mapper's linear
# target can, and maps them as before). They are verified on the host instead: the disk is the
# host's uncompressed copy of the published one, which it checks against the hash image.json
# gives (direct_mapped.system_disk, which dsa-release direct-mapped records), attached read
# only. The partitions in DIRECT_MAPPED_VERIFIED keep their entries as they are, dm-verity
# included, and the host's copy keeps their bytes as they are: first stage init sets up
# verified boot only for an entry it mounts with dm-verity, so with none it would check no
# vbmeta and report no AVB version. With one, the verified boot data (vbmeta and its chained
# images, and the boot images' hashes) is checked as in a normal boot.
DIRECT_MAPPED_FSTAB_SUFFIX = "dsa_dax"
# The logical partitions the direct-mapped table still verifies with dm-verity: odm, a few
# hundred KiB in every image, whose hashtree is in the top-level vbmeta.
DIRECT_MAPPED_VERIFIED = ("odm",)
# The system disk's size is a whole number of these: Linux maps persistent memory in 2 MiB
# sections, and a region of another size gets no page structs, so no DAX.
SYSTEM_DISK_ALIGNMENT = 2 << 20
DIRECT_MAPPED_FSTAB = f"fstab.{DIRECT_MAPPED_FSTAB_SUFFIX}"
DIRECT_MAPPED_MOUNT_OPTION = "dax=always"
# The fs_mgr flags that set up dm-verity for an entry.
VERITY_FLAGS = ("avb", "avb_keys")
DIRECT_MAPPED_FSTAB_HEADER = """\
# The guest's mount table for a boot whose read-only disks the host maps as persistent memory
# (the host's direct-mapped mode). Made from fstab.dsa by make-image.py: the logical partitions
# mount with dax=always and without dm-verity, which cannot pass DAX through, all but odm, which
# keeps dm-verity so first stage init still checks the verified boot data; everything else is
# fstab.dsa's. erofs falls back to its page cache, with a line in the kernel log, wherever the
# device or a file cannot be mapped (a compressed file, a disk on SCSI).
"""


def direct_mapped_entry(uncompressed_erofs):
    """image.json's "direct_mapped": the mount table the host names for that mode, and whether
    the read-only partitions were built uncompressed."""
    return {"fstab_suffix": DIRECT_MAPPED_FSTAB_SUFFIX, "uncompressed_erofs": bool(uncompressed_erofs),
            "verified_partitions": list(DIRECT_MAPPED_VERIFIED)}


# What dsa-release direct-mapped adds to image.json's "direct_mapped": the host's copy of the
# system disk, its format, size, SHA-256 and super partition size.
SYSTEM_DISK_KEYS = {"format": int, "bytes": int, "sha256": str, "super_bytes": int}


def direct_mapped_fstab(text):
    """The mount table for the direct-mapped mode, from `text`, fstab.dsa."""
    lines = [DIRECT_MAPPED_FSTAB_HEADER]
    for line in text.splitlines(keepends=True):
        fields = line.split()
        if (line.startswith("#") or len(fields) < 5 or "logical" not in fields[4].split(",")
                or fields[0] in DIRECT_MAPPED_VERIFIED):
            lines.append(line)
            continue
        options = [o for o in fields[3].split(",") if o != DIRECT_MAPPED_MOUNT_OPTION]
        flags = [f for f in fields[4].split(",") if f.split("=", 1)[0] not in VERITY_FLAGS]
        lines.append(" ".join(fields[:3] + [",".join(options + [DIRECT_MAPPED_MOUNT_OPTION]),
                                            ",".join(flags)]) + "\n")
    return "".join(lines)


# What --uncompressed-erofs sets in the build's misc_info.txt, which add_img_to_target_files
# builds the read-only partitions from. erofs maps a file directly (DAX) only when its data is
# stored whole, a block per block: never a compressed file, and never one whose last block is
# kept inline in its inode. The published build compresses every file but its APEXes with
# lz4hc. So no compressor and no compression hints, and 4 KiB chunks (--chunksize 4096 in
# build_image.py), the chunk-based layout erofs maps directly too, which also stores identical
# blocks once.
UNCOMPRESSED_EROFS_PROPS = {
    "erofs_default_compressor": "none",
    "erofs_share_dup_blocks": "true",
}
# Keys that would bring compression back for one partition or for some files.
UNCOMPRESSED_EROFS_DROPPED = re.compile(r"^(?:\w+_)?erofs_(?:compressor|compress_hints|default_compress_hints"
                                        r"|pcluster_size|use_legacy_compression)$")
MISC_INFO = "META/misc_info.txt"


def direct_mapped_problems(names, read, entry):
    """The problems with an image's direct-mapped mode, given the names in its target files, a
    function that reads one, and image.json's "direct_mapped": each fstab.dsa has the mapped
    table beside it, made from it, and image.json says so; an image that says its read-only
    partitions are uncompressed was built from a misc_info.txt that compresses nothing."""
    described = {k: v for k, v in entry.items() if k != "system_disk"} if isinstance(entry, dict) else entry
    if described != direct_mapped_entry(entry.get("uncompressed_erofs") if isinstance(entry, dict) else False):
        return [f"image.json describes the direct-mapped mode as {entry!r}, not with the mount table "
                f"{DIRECT_MAPPED_FSTAB}, so the host cannot boot the image with its disks mapped"]
    problems = []
    disk = entry.get("system_disk")
    if disk is not None and (not isinstance(disk, dict) or set(disk) != set(SYSTEM_DISK_KEYS)
                             or any(not isinstance(disk[k], t) for k, t in SYSTEM_DISK_KEYS.items())
                             or len(disk["sha256"]) != 64 or disk["bytes"] % SYSTEM_DISK_ALIGNMENT):
        problems.append(f"image.json describes the host's copy of the system disk as {disk!r}, which the "
                        "host cannot check its copy against")
    for directory in FSTAB_DIRS:
        normal, mapped = directory + "fstab.dsa", directory + DIRECT_MAPPED_FSTAB
        if normal not in names:
            continue
        if mapped not in names:
            problems.append(f"{mapped} is missing, so a direct-mapped boot finds no mount table")
            continue
        text = read(mapped).decode(errors="replace")
        if text != direct_mapped_fstab(read(normal).decode(errors="replace")):
            problems.append(f"{mapped} is not the direct-mapped table made from {normal}")
        for line in text.splitlines():
            fields = line.split()
            if line.startswith("#") or len(fields) < 5 or "logical" not in fields[4].split(","):
                continue
            if fields[0] in DIRECT_MAPPED_VERIFIED:
                if DIRECT_MAPPED_MOUNT_OPTION in fields[3].split(",") or "avb" not in [
                        f.split("=", 1)[0] for f in fields[4].split(",")]:
                    problems.append(f"{mapped} does not verify {fields[1]} with dm-verity, so first stage "
                                    "init checks no verified boot data")
                continue
            if DIRECT_MAPPED_MOUNT_OPTION not in fields[3].split(","):
                problems.append(f"{mapped} mounts {fields[1]} without {DIRECT_MAPPED_MOUNT_OPTION}")
            if any(f.split("=", 1)[0] in VERITY_FLAGS for f in fields[4].split(",")):
                problems.append(f"{mapped} sets up dm-verity for {fields[1]}, which cannot be mapped")
    if MISC_INFO in names:
        info = read(MISC_INFO).decode(errors="replace").splitlines()
        settings = dict(line.split("=", 1) for line in info if "=" in line)
        dynamic = settings.get("dynamic_partition_list")
        for name in DIRECT_MAPPED_VERIFIED:
            if dynamic is not None and name not in dynamic.split():
                problems.append(f"the image has no {name} partition, which a direct-mapped boot verifies "
                                "so first stage init checks the verified boot data")
    if entry["uncompressed_erofs"] and MISC_INFO in names:
        info = read(MISC_INFO).decode(errors="replace").splitlines()
        settings = dict(line.split("=", 1) for line in info if "=" in line)
        for key, value in UNCOMPRESSED_EROFS_PROPS.items():
            if settings.get(key) != value:
                problems.append(f"image.json says the read-only partitions are uncompressed, but "
                                f"{MISC_INFO} sets {key}={settings.get(key)}")
        left = sorted(key for key in settings if UNCOMPRESSED_EROFS_DROPPED.match(key))
        if left:
            problems.append(f"image.json says the read-only partitions are uncompressed, but "
                            f"{MISC_INFO} still sets {', '.join(left)}")
    return problems


def uncompressed_erofs_misc_info(text):
    """`text`, a misc_info.txt, with the read-only erofs partitions built uncompressed and in
    4 KiB chunks (UNCOMPRESSED_EROFS_PROPS)."""
    kept = []
    for line in text.splitlines():
        key = line.split("=", 1)[0].strip()
        if key in UNCOMPRESSED_EROFS_PROPS or UNCOMPRESSED_EROFS_DROPPED.match(key):
            continue
        kept.append(line)
    kept += [f"{key}={value}" for key, value in UNCOMPRESSED_EROFS_PROPS.items()]
    return "\n".join(kept) + "\n"

# The transport library stays in vendor with the rest of the Cuttlefish graphics stack.
# Supplying it at image-build time keeps the signed target_files archive as the single
# source from which AVB-protected partitions are generated.
GFXSTREAM_LIBRARY = "VENDOR/lib64/libOpenglSystemCommon.so"
VULKAN_RANCHU_LIBRARY = "VENDOR/lib64/hw/vulkan.ranchu.so"

# DSA's composer HAL (dsa/guest/hwcomposer), which sends the host each task's frames, and
# Cuttlefish's composers, which compose the whole display and go when DSA's is installed.
HWCOMPOSER_DIR = REPO / "dsa/guest/hwcomposer"
HWCOMPOSER_BINARY = "VENDOR/bin/hw/dsa-hwcomposer"
HWCOMPOSER_RC = "VENDOR/etc/init/dsa-hwcomposer.rc"
HWCOMPOSER_MANIFEST = "VENDOR/etc/vintf/manifest/dsa-hwcomposer.xml"
# The vendor policy's composer domain: init starts the binary in it, and it may serve the
# composer HAL, reach the host renderer over vsock and call dsa-channeld.
HWCOMPOSER_CONTEXT = "/vendor/bin/hw/dsa-hwcomposer u:object_r:hal_graphics_composer_default_exec:s0"
CUTTLEFISH_COMPOSER_APEXES = [
    "com.android.hardware.graphics.composer.ranchu",
    "com.android.hardware.graphics.composer.drm_hwcomposer",
]
# DSA's power and health HALs (dsa/guest/power), which take the guest's power hints to the host
# and give the guest the host's battery, and the Cuttlefish APEXes whose HALs they replace.
# Cuttlefish's power APEX also holds its power statistics HAL, a mock the framework does not
# need. Each runs in the vendor policy's own domain for its HAL; power.cil lets both reach
# dsa-channeld.
POWER_DIR = REPO / "dsa/guest/power"
POWER_FILES = {
    "VENDOR/bin/hw/dsa-power": None,
    "VENDOR/bin/hw/dsa-health": None,
    "VENDOR/etc/init/dsa-power.rc": POWER_DIR / "dsa-power.rc",
    "VENDOR/etc/init/dsa-health.rc": POWER_DIR / "dsa-health.rc",
    "VENDOR/etc/vintf/manifest/dsa-power.xml": POWER_DIR / "dsa-power.xml",
    "VENDOR/etc/vintf/manifest/dsa-health.xml": POWER_DIR / "dsa-health.xml",
}
POWER_CONTEXTS = [
    (r"/vendor/bin/hw/dsa-power", "/vendor/bin/hw/dsa-power u:object_r:hal_power_default_exec:s0"),
    (r"/vendor/bin/hw/dsa-health", "/vendor/bin/hw/dsa-health u:object_r:hal_health_default_exec:s0"),
]
CUTTLEFISH_POWER_APEXES = [
    "com.android.hardware.power",
    "com.google.cf.health",
]
# DSA's primary audio module (dsa/guest/audio), which plays the guest's sound on the host's
# default output device. It runs in the audio HAL's domain and serves IModule/default, which
# the image's audio APEX already declares. That APEX's service makes a module for each one
# its policy file lists, so the primary one leaves the file and the service keeps the rest
# (remote submix, Bluetooth), the configuration and the effects.
AUDIO_DIR = REPO / "dsa/guest/audio"
AUDIO_BINARY = "VENDOR/bin/hw/dsa-audio"
AUDIO_RC = "VENDOR/etc/init/dsa-audio.rc"
AUDIO_CONTEXT = "/vendor/bin/hw/dsa-audio u:object_r:hal_audio_default_exec:s0"
AUDIO_POLICY_CONFIG = re.compile(r"^VENDOR/etc/audio_policy_configuration[^/]*\.xml$")
PRIMARY_AUDIO_INCLUDE = re.compile(
    r'[ \t]*(<!--[^>]*Primary Audio HAL[^>]*-->[ \t]*\n[ \t]*)?'
    r'<xi:include href="primary_audio_policy_configuration\.xml"\s*/>[ \t]*\n?'
)


def without_primary_audio_module(text):
    """The audio policy file without its primary module, which dsa-audio serves instead."""
    return PRIMARY_AUDIO_INCLUDE.sub("", text)


# DSA's GNSS HAL (dsa/guest/gnss), which gives the guest the host computer's location, and the
# Cuttlefish GNSS HAL it replaces, whichever way the image carries it: an APEX, or a binary
# with its init script and VINTF fragment. Two HALs would both claim IGnss/default. It runs in
# the vendor policy's GNSS domain; gnss.cil lets it reach dsa-channeld.
GNSS_DIR = REPO / "dsa/guest/gnss"
GNSS_FILES = {
    "VENDOR/bin/hw/dsa-gnss": None,
    "VENDOR/etc/init/dsa-gnss.rc": GNSS_DIR / "dsa-gnss.rc",
    "VENDOR/etc/vintf/manifest/dsa-gnss.xml": GNSS_DIR / "dsa-gnss.xml",
}
GNSS_CONTEXT = "/vendor/bin/hw/dsa-gnss u:object_r:hal_gnss_default_exec:s0"
CUTTLEFISH_GNSS_APEXES = [
    "com.google.cf.gnss",
    "com.android.hardware.gnss",
]
CUTTLEFISH_GNSS_FOLDERS = [
    "VENDOR/bin/hw/",
    "VENDOR/etc/init/",
    "VENDOR/etc/vintf/manifest/",
]
# DSA's Bluetooth HAL (dsa/guest/bluetooth), a virtual controller that lends the host's
# Bluetooth to Android's stack, in the place of Cuttlefish's (com.google.cf.bt, removed with the
# other HALs a VM has no device for). It runs in the vendor Bluetooth HAL domain as a lazy
# service, started only while the adapter is on; bluetooth.cil lets it reach dsa-channeld. With
# it the image declares the Bluetooth features again (BLUETOOTH_FEATURES), and Settings keeps
# the screens it can only show with Bluetooth (edit_settings_apk).
BLUETOOTH_DIR = REPO / "dsa/guest/bluetooth"
BLUETOOTH_FILES = {
    "VENDOR/bin/hw/dsa-bluetooth": None,
    "VENDOR/etc/init/dsa-bluetooth.rc": BLUETOOTH_DIR / "dsa-bluetooth.rc",
    "VENDOR/etc/vintf/manifest/dsa-bluetooth.xml": BLUETOOTH_DIR / "dsa-bluetooth.xml",
}
BLUETOOTH_CONTEXT = "/vendor/bin/hw/dsa-bluetooth u:object_r:hal_bluetooth_default_exec:s0"
# Where the HAL keeps what names the keys the stack holds for remote centrals it paired the stack
# with, so they outlive its process: dsa-bluetooth.rc makes the folder, and this label keeps it
# to the Bluetooth HAL (bluetooth.cil).
BLUETOOTH_DATA_DIR = "/data/vendor/dsa_bluetooth"
BLUETOOTH_DATA_CONTEXT = f"{BLUETOOTH_DATA_DIR}(/.*)? u:object_r:dsa_bluetooth_data_file:s0"
BLUETOOTH_DATA_MKDIR = f"    mkdir {BLUETOOTH_DATA_DIR} 0700 bluetooth bluetooth"
# The features unavailable-features.xml withdraws only while the image has no Bluetooth HAL:
# declared without one, system_server starts a Bluetooth stack that waits for a controller
# forever.
BLUETOOTH_FEATURES = ["android.hardware.bluetooth", "android.hardware.bluetooth_le"]


def unavailable_features(bluetooth=False):
    """The features the image withdraws (unavailable-features.xml), the Bluetooth ones only
    while it has no Bluetooth HAL."""
    text = (HERE / "unavailable-features.xml").read_text()
    if bluetooth:
        text = "".join(line for line in text.splitlines(keepends=True)
                       if not any(f'<unavailable-feature name="{f}" />' in line for f in BLUETOOTH_FEATURES))
    return text.encode()

# DSA's Codec 2.0 HAL (dsa/guest/codec2), whose video decoders decode on the host's GPU. It
# runs in the vendor codec domain (mediacodec); codec2.cil lets it reach the host's video port
# and map the buffers it writes pictures into. Its decoders are listed in
# media_codecs_c2.xml, which the framework reads after the vendor's media_codecs.xml.
CODEC2_DIR = REPO / "dsa/guest/codec2"
CODEC2_FILES = {
    "VENDOR/bin/hw/dsa-codec2": None,
    "VENDOR/etc/init/dsa-codec2.rc": CODEC2_DIR / "dsa-codec2.rc",
    "VENDOR/etc/vintf/manifest/dsa-codec2.xml": CODEC2_DIR / "dsa-codec2.xml",
    "VENDOR/etc/media_codecs_c2.xml": CODEC2_DIR / "media_codecs_c2.xml",
}
CODEC2_CONTEXT = "/vendor/bin/hw/dsa-codec2 u:object_r:mediacodec_exec:s0"
CODEC2_INSTANCE = "android.hardware.media.c2.IComponentStore/default"
CODEC2_SERVICE_CONTEXT = f"{CODEC2_INSTANCE} u:object_r:hal_codec2_service:s0"
# The framework's codec buffers come from plain allocations, passed as handles, instead of
# buffer pools: the guest's codec HAL takes its input as handles. Only the output to a
# surface keeps its pool (BUFFERQUEUE, 1 << 18), which reaches the HAL as the surface's
# allocator. The guest's software decoders take handles as well.
CODEC2_PROPS = {"debug.stagefright.c2-poolmask": str(1 << 18)}
# DSA's sensors HAL (dsa/guest/sensors), which shows the host's accelerometer, gyroscope,
# orientation, light, magnetic field, pressure, proximity and hinge angle sensors to Android,
# and the Cuttlefish APEXes whose sensors HAL it replaces. It runs in the vendor sensors
# domain; sensors.cil lets it reach the host's sensor port over vsock.
SENSORS_DIR = REPO / "dsa/guest/sensors"
SENSORS_FILES = {
    "VENDOR/bin/hw/dsa-sensors": None,
    "VENDOR/etc/init/dsa-sensors.rc": SENSORS_DIR / "dsa-sensors.rc",
    "VENDOR/etc/vintf/manifest/dsa-sensors.xml": SENSORS_DIR / "dsa-sensors.xml",
}
SENSORS_CONTEXT = "/vendor/bin/hw/dsa-sensors u:object_r:hal_sensors_default_exec:s0"
CUTTLEFISH_SENSORS_APEXES = [
    "com.android.hardware.sensors",
    "com.google.cf.sensors",
]
# Where a sensors HAL installed as plain files keeps its service, init script and sub-HAL
# libraries. The interface libraries (VENDOR/lib64/android.hardware.sensors*.so) are not in
# these folders and stay: DSA's HAL links them.
CUTTLEFISH_SENSORS_FOLDERS = [
    "VENDOR/bin/hw/",
    "VENDOR/etc/init/",
    "VENDOR/lib/hw/",
    "VENDOR/lib64/hw/",
]
# The multi-HAL's list of sub-HALs to load.
CUTTLEFISH_SENSORS_CONFIG = "VENDOR/etc/sensors/"
# DSA's camera provider HAL (dsa/guest/camera), which lends the host computer's cameras to
# Android, and the Cuttlefish APEX whose emulated cameras it replaces. It runs in the vendor
# camera HAL domain (hal_camera_default); camera.cil lets it reach the host's camera port and
# map the apps' buffers it writes pictures into. Apps reach it through cameraserver, so
# Android's camera permission applies. The features file declares the cameras a computer
# has, so apps that need a camera install and offer it.
CAMERA_DIR = REPO / "dsa/guest/camera"
CAMERA_FILES = {
    "VENDOR/bin/hw/dsa-camera": None,
    "VENDOR/etc/init/dsa-camera.rc": CAMERA_DIR / "dsa-camera.rc",
    "VENDOR/etc/vintf/manifest/dsa-camera.xml": CAMERA_DIR / "dsa-camera.xml",
    "VENDOR/etc/permissions/dsa-camera-features.xml": CAMERA_DIR / "dsa-camera-features.xml",
}
CAMERA_CONTEXT = "/vendor/bin/hw/dsa-camera u:object_r:hal_camera_default_exec:s0"
CAMERA_INSTANCE = "android.hardware.camera.provider.ICameraProvider/internal/0"
CAMERA_SERVICE_CONTEXT = f"{CAMERA_INSTANCE} u:object_r:hal_camera_service:s0"
CAMERA_APEX_MODULE = "com.google.emulated.camera.provider.hal"
# Both variants: apexd activates whichever is left, and either declares the same provider
# instance as DSA's camera HAL, which fails the whole vendor VINTF manifest.
CUTTLEFISH_CAMERA_APEXES = [
    "com.google.emulated.camera.provider.hal",
    "com.google.emulated.camera.provider.hal.fastscenecycle",
]
# The freeform display every task window lives on, as the hwcomposer reads it from
# ro.boot.dsa.*. The host shows windows, not this display, so its size bounds a window's.
# These are defaults: the host replaces the width and height from the user's monitors.
DISPLAY_BOOTCONFIG = {
    "display_width": 1920,
    "display_height": 1080,
    "display_dpi": DISPLAY_DPI,
}

# Turns on the zram swap fstab.dsa declares, and tunes the kernel for it.
MEMORY_RC = "VENDOR/etc/init/dsa-memory.rc"
# Sets the density SurfaceFlinger starts at from the boot's androidboot.lcd_density.
DISPLAY_RC = "VENDOR/etc/init/dsa-display.rc"
# The window manager's base settings for the guest's display, which it reads from the product
# partition's etc/display_settings.xml, else the vendor's, below the user's own
# (/data/system/display_settings.xml). The display is fixed to the user rotation
# (fixedToUserRotation, IWindowManager.FIXED_TO_USER_ROTATION_ENABLED): the window manager then
# gives it the user rotation, 0, whatever an app asks for (setRequestedOrientation, a
# manifest's screenOrientation, a full screen task) and whatever the accelerometer says, and
# never turns it. An app that asks for portrait or landscape still gets a task window of that
# shape from the host, as before. Turning auto-rotation off (AUTO_ROTATION) alone would leave
# an app's own request for an orientation turning the whole display.
#
# The display is named by its port (identifier 1, IDENTIFIER_PORT): the hwcomposer gives no
# identification data (EDID), so SurfaceFlinger names its one display by the legacy primary
# port, 0, on Android 16 and 17, and its unique id is derived from that. A product file would
# replace this one, so the image has none (DISPLAY_SETTINGS_SHADOWS).
DISPLAY_SETTINGS = "VENDOR/etc/display_settings.xml"
DISPLAY_SETTINGS_SHADOWS = ("PRODUCT/etc/display_settings.xml",)
DISPLAY_SETTINGS_IDENTIFIER_PORT = 1
DISPLAY_SETTINGS_NAME = "port:0"
FIXED_TO_USER_ROTATION_ENABLED = 2


def display_settings_xml():
    """The window manager's base settings for the guest's display (DISPLAY_SETTINGS)."""
    return ("<?xml version='1.0' encoding='utf-8' standalone='yes' ?>\n"
            "<!-- The guest's display never turns: the host turns each task's window. Written by"
            " make-image.py. -->\n"
            "<display-settings>\n"
            f'    <config identifier="{DISPLAY_SETTINGS_IDENTIFIER_PORT}" />\n'
            f'    <display name="{DISPLAY_SETTINGS_NAME}" userRotationMode="1" userRotation="0"'
            f' fixedToUserRotation="{FIXED_TO_USER_ROTATION_ENABLED}" />\n'
            "</display-settings>\n")


def display_rotation_problems(names, read):
    """What would let the guest's display turn by itself, in an image whose names are `names`
    and whose files `read` reads: auto-rotation supported by the framework overlay or on by
    default in the SettingsProvider overlay, or a display not fixed to the user rotation by the
    window manager's base settings."""
    problems = []
    turns = "so Android turns its display by itself and an app on a turned convertible shows upside down"
    for path, name in [(FRAMEWORK_OVERLAY_APK, AUTO_ROTATION),
                       (f"VENDOR/overlay/{SETTINGS_PROVIDER_OVERLAY_APK}", ACCELEROMETER_ROTATION_DEFAULT)]:
        if path not in names:
            problems.append(f"{path} is missing, so nothing sets {name} to false, {turns}")
            continue
        try:
            found = arsc_booleans(apk_resource_table(read(path))).get(name)
        except (zipfile.BadZipFile, KeyError, ValueError, IndexError, struct.error):
            problems.append(f"{path}: its resource table cannot be read, so {name} is not known to be false")
            continue
        if not found:
            problems.append(f"{path}: {name} has no value, {turns}")
        elif any(found):
            problems.append(f"{path}: {name} is true, not false, {turns}")
    for shadow in DISPLAY_SETTINGS_SHADOWS:
        if shadow in names:
            problems.append(f"{shadow} is in the image, so the window manager reads it instead of "
                            f"{DISPLAY_SETTINGS}, {turns}")
    if DISPLAY_SETTINGS not in names:
        problems.append(f"{DISPLAY_SETTINGS} is missing, so an app's request for an orientation turns the "
                        "guest's display")
        return problems
    try:
        root = ET.fromstring(read(DISPLAY_SETTINGS))
    except ET.ParseError as error:
        problems.append(f"{DISPLAY_SETTINGS} cannot be read ({error}), so the window manager ignores it and "
                        "an app's request for an orientation turns the guest's display")
        return problems
    config = root.find("config")
    displays = [d for d in root.findall("display") if d.get("name") == DISPLAY_SETTINGS_NAME]
    if root.tag != "display-settings":
        problems.append(f"{DISPLAY_SETTINGS} is not a display-settings file")
    elif config is None or config.get("identifier") != str(DISPLAY_SETTINGS_IDENTIFIER_PORT):
        problems.append(f"{DISPLAY_SETTINGS} does not name displays by port, so its {DISPLAY_SETTINGS_NAME} "
                        "entry matches no display")
    elif not displays:
        problems.append(f"{DISPLAY_SETTINGS} has no entry for {DISPLAY_SETTINGS_NAME}, the guest's display")
    elif displays[0].get("fixedToUserRotation") != str(FIXED_TO_USER_ROTATION_ENABLED):
        problems.append(f"{DISPLAY_SETTINGS} does not fix {DISPLAY_SETTINGS_NAME} to the user rotation "
                        f"(fixedToUserRotation={FIXED_TO_USER_ROTATION_ENABLED}), so an app's request for an "
                        "orientation turns the guest's display")
    return problems
# Main thread timing for the input trace (dsa-trace.rc). A system script, so init itself runs it.
TRACE_RC = "SYSTEM/etc/init/dsa-trace.rc"
# Quiets the serial console once boot completes, so it carries only the kernel's early boot and
# a panic. A system script, because only init itself may write the kernel's printk levels.
CONSOLE_RC = "SYSTEM/etc/init/dsa-console.rc"
SU_GUARD_RC = "SYSTEM/etc/init/dsa-su-guard.rc"
# Has the kernel shut Android down when it is asked to power the VM off. A system script, because
# only init itself may write what the kernel runs.
POWER_OFF_RC = "SYSTEM/etc/init/dsa-power-off.rc"
# Writes the user's adb public key, which the host passes at each boot, into adbd's list of keys
# while developer mode is on. A system script, because only init itself may write /data/misc/adb.
ADB_RC = "SYSTEM/etc/init/dsa-adb.rc"
SYSTEM_FS_CONFIG = "META/filesystem_config.txt"
TRACE_FS_CONFIG = [
    "system/etc/init/dsa-trace.rc 0 0 644 capabilities=0x0",
    "system/etc/init/dsa-console.rc 0 0 644 capabilities=0x0",
    "system/etc/init/dsa-power-off.rc 0 0 644 capabilities=0x0",
    "system/etc/init/dsa-adb.rc 0 0 644 capabilities=0x0",
]
# ARM app translation. The host puts androidboot.dsa.arm_translation=on in the boot's
# bootconfig while the user has a translation package installed (`dsa arm-translation
# install`) and on, and androidboot.dsa.arm_translation=default while they have none and the
# image carries its own default package (ARM_TRANSLATION_DEFAULT_IMAGE). The product
# build.prop, read last, then imports the native bridge and ABI properties from the "on" or
# "default" file; otherwise from the "off" file, which sets nothing. An image without a default
# package has no "default" file, so a boot told to use one still installs x86_64 apps only.
# ro.* properties are fixed once read, so this is decided at boot. The init script mounts the
# package over /system before the zygote starts; a system script, because only init itself may
# mount there.
ARM_TRANSLATION_RC = "SYSTEM/etc/init/dsa-arm-translation.rc"
ARM_TRANSLATION_PROPS = {
    "SYSTEM/etc/dsa/arm-translation-on.prop": HERE / "arm-translation-on.prop",
    "SYSTEM/etc/dsa/arm-translation-off.prop": HERE / "arm-translation-off.prop",
}
# The default package's system image and properties, in an x86_64 image made with
# --arm-translation. The properties are the "on" file's: the default package is laid over the
# system exactly as a user's is.
ARM_TRANSLATION_DEFAULT_IMAGE = "SYSTEM/etc/dsa/arm-translation/default.img"
ARM_TRANSLATION_DEFAULT_PROPS = "SYSTEM/etc/dsa/arm-translation-default.prop"
ARM_TRANSLATION_DEFAULT_GUEST_PATH = "/system/etc/dsa/arm-translation/default.img"
ARM_TRANSLATION_DEFAULT_FS_CONFIG = [
    "system/etc/dsa/arm-translation 0 0 755 capabilities=0x0",
    "system/etc/dsa/arm-translation/default.img 0 0 644 capabilities=0x0",
    "system/etc/dsa/arm-translation-default.prop 0 0 644 capabilities=0x0",
]
ARM_TRANSLATION_PRODUCT_PROPS = "PRODUCT/etc/build.prop"
ARM_TRANSLATION_IMPORT = "import /system/etc/dsa/arm-translation-${ro.boot.dsa.arm_translation:-off}.prop"
ARM_TRANSLATION_FS_CONFIG = [
    "system/etc/init/dsa-arm-translation.rc 0 0 644 capabilities=0x0",
    "system/etc/dsa 0 0 755 capabilities=0x0",
    "system/etc/dsa/arm-translation-on.prop 0 0 644 capabilities=0x0",
    "system/etc/dsa/arm-translation-off.prop 0 0 644 capabilities=0x0",
]
# Where an x86_64 image makes a translation package reachable, without laying anything over
# /system/bin, /system/lib64 or /system/etc: an overlay there makes the services in the folder
# run through overlayfs, which looks each file up with init's credentials, and init may not
# read most services' programs, so their exec fails (bpfloader's first, which reboots Android).
# The init script binds the package's folders onto these empty folders and its linker
# configuration onto the empty file. /system_ext/lib64 is on the system namespace's linker
# search path, where the zygote finds the bridge by name, and the system_ext partition has no
# libraries of its own there; the runners go under /system/bin/, where the linker gives a
# program the system section of its configuration. The links lead the translators that carry
# them to their CPU description and their own folder in the mount, and the runner names older
# packages' rules give to the bound runners. arm64 images take none of this: their own linker
# reads /system/etc/ld.config.arm64.txt, which would then be empty.
ARM_TRANSLATION_MOUNT = "/mnt/dsa-arm-translation"
ARM_TRANSLATION_FOLDERS = {
    "SYSTEM_EXT/lib64": "system/lib64",
    "SYSTEM/lib64/arm64": "system/lib64/arm64",
    "SYSTEM/bin/arm64": "system/bin/arm64",
    "SYSTEM/bin/dsa-arm-translation": "system/bin",
}
ARM_TRANSLATION_LINKER_CONFIG = "SYSTEM/etc/ld.config.arm64.txt"
# The library Berberis (Digitalis) runs its translated code in. It opens it by this absolute
# path, never by name, so that it can load it at an address it reserved first; with the
# package's system/lib64 bound onto /system_ext/lib64 alone, the path held nothing and every
# ARM app aborted as it started ("exec_region_elf_backed.cc:48: CHECK failed: 0 != 0"). The
# image carries an empty file there, and the init script binds the package's onto it. A link
# into the mount would not do: the linker checks the path it really opened, which would be
# under /mnt, against the system namespace, which may not load from there.
ARM_TRANSLATION_EXEC_REGION = "SYSTEM/lib64/libberberis_exec_region.so"
# The empty files the init script binds a package's files onto, each with what is lost
# without it.
ARM_TRANSLATION_BOUND_FILES = {
    ARM_TRANSLATION_LINKER_CONFIG: "the translator's ARM64 linker has no namespaces",
    ARM_TRANSLATION_EXEC_REGION: "the translator cannot load the library its code runs in, and "
                                 "every ARM app aborts as it starts",
}
# The runners Berberis (Digitalis) and Google's translator name in their binfmt_misc rules,
# led to where the package's system/bin is bound. Packages made now name the bound place
# themselves (make-package.py, and the host for Google's); these keep a package made before,
# such as a release's default translator, starting its ARM64 programs.
ARM_TRANSLATION_RUNNERS = ["berberis_program_runner_binfmt_misc_arm64",
                           "ndk_translation_program_runner_binfmt_misc_arm64"]
ARM_TRANSLATION_LINKS = {
    "SYSTEM/etc/cpuinfo.arm64.txt": f"{ARM_TRANSLATION_MOUNT}/system/etc/cpuinfo.arm64.txt",
    "SYSTEM/etc/berberis": f"{ARM_TRANSLATION_MOUNT}/system/etc/berberis",
    **{f"SYSTEM/bin/{runner}": f"dsa-arm-translation/{runner}" for runner in ARM_TRANSLATION_RUNNERS},
}
ARM_TRANSLATION_REACH_FS_CONFIG = {
    "META/filesystem_config.txt": [
        "system/lib64/arm64 0 0 755 capabilities=0x0",
        "system/bin/arm64 0 0 755 capabilities=0x0",
        "system/bin/dsa-arm-translation 0 0 755 capabilities=0x0",
        "system/etc/ld.config.arm64.txt 0 0 644 capabilities=0x0",
        "system/lib64/libberberis_exec_region.so 0 0 644 capabilities=0x0",
        "system/etc/cpuinfo.arm64.txt 0 0 644 capabilities=0x0",
        "system/etc/berberis 0 0 644 capabilities=0x0",
        *[f"system/bin/{runner} 0 0 755 capabilities=0x0" for runner in ARM_TRANSLATION_RUNNERS],
    ],
    "META/system_ext_filesystem_config.txt": [
        "system_ext/lib64 0 0 755 capabilities=0x0",
    ],
}


def arm_translation_reach_names():
    """Every target_files name the x86_64 image adds to reach a translation package."""
    return ([folder + "/" for folder in ARM_TRANSLATION_FOLDERS] + list(ARM_TRANSLATION_BOUND_FILES)
            + list(ARM_TRANSLATION_LINKS))


def arm_translation_reach_conflicts(names):
    """What a build's own target files already have where the image binds a translation
    package or puts its links: a file there would be hidden, or would hide the package's."""
    conflicts = []
    for folder in ARM_TRANSLATION_FOLDERS:
        inside = sorted(name for name in names if name.startswith(folder + "/") and name != folder + "/")
        if inside or folder in names:
            conflicts.append(f"{folder} already has {inside[:3] or [folder]}, which binding the ARM "
                             "translation package there would hide")
    for name in [*ARM_TRANSLATION_BOUND_FILES, *ARM_TRANSLATION_LINKS]:
        if name in names or any(other.startswith(name + "/") for other in names):
            conflicts.append(f"{name} is already in the build, where the ARM translation package "
                             "goes")
    return conflicts


def check_arm_translation_reach(manifest, names, read, info=None):
    """The problems with where an image makes a translation package reachable, given the names
    in its target files, a function that reads one, and one that gives a name's zip entry. An
    x86_64 image has each empty folder, the empty linker configuration and the links into the
    mount; an arm64 image has none of them, above all no linker configuration for arm64, which
    its own linker would read."""
    arch = manifest.get("arch") or DEFAULT_ARCH
    added = arm_translation_reach_names()
    if arch != "x86_64":
        return [f"the {arch} image has {name}, which only an x86_64 image's translator needs"
                for name in added if name in names or name.rstrip("/") in names]
    problems = []
    for folder in ARM_TRANSLATION_FOLDERS:
        inside = [name for name in names if name.startswith(folder + "/") and name != folder + "/"]
        if folder + "/" not in names and not inside:
            problems.append(f"{folder} is missing, so the ARM translation package has nowhere to go")
        elif inside:
            problems.append(f"{folder} holds {sorted(inside)[:3]}, which the ARM translation package "
                            "hides")
    for name, lost in ARM_TRANSLATION_BOUND_FILES.items():
        if name not in names:
            problems.append(f"{name} is missing, so {lost}")
        elif read(name):
            problems.append(f"{name} is not empty: it is the build's, not the place the package's "
                            "goes")
    for name, target in ARM_TRANSLATION_LINKS.items():
        if name not in names:
            problems.append(f"{name} is missing, so a translator never finds its own {target}")
            continue
        entry = info(name) if info is not None else None
        if entry is not None and not stat.S_ISLNK(entry.external_attr >> 16):
            problems.append(f"{name} is not a link to {target}")
        elif read(name).decode(errors="replace") != target:
            problems.append(f"{name} does not lead to {target}")
    return problems


# The folders nothing may be laid over or bound onto: the partitions' roots and the folders the
# system's own programs and libraries are in. A service started from one through overlayfs is
# looked up with init's credentials, which may not read most services' programs, so it fails.
PROGRAM_FOLDERS = {"/system", "/system/bin", "/system/xbin", "/system/lib64", "/system/lib",
                   "/system/etc", "/product", "/product/bin", "/product/lib64", "/system_ext",
                   "/system_ext/bin", "/vendor", "/vendor/bin", "/vendor/lib64", "/odm"}


def mounts_onto(rc):
    """Each mount command of an init script: its type and where it mounts."""
    found = []
    for line in rc.splitlines():
        words = line.split()
        if len(words) >= 4 and words[0] == "mount":
            found.append((words[1], words[3]))
    return found


def program_folder_problems(rc_name, rc):
    """The mounts of the init script `rc_name` that lay something over a folder of the
    system's programs (PROGRAM_FOLDERS), and, for the translation script, any overlay."""
    problems = []
    for kind, point in mounts_onto(rc):
        if point.rstrip("/") in PROGRAM_FOLDERS:
            problems.append(f"{rc_name} mounts {kind} onto {point}, so the services there run through "
                            "it and fail to start")
        elif rc_name == "dsa-arm-translation.rc" and kind == "overlay":
            problems.append(f"{rc_name} lays an overlay over {point}; the package is bound onto "
                            "folders of its own")
    return problems


def directory_entry(name):
    """A zip entry for the empty folder `name` (ending in /)."""
    info = zipfile.ZipInfo(name)
    info.external_attr = (0o40755 << 16) | 0x10
    return info


def link_entry(name):
    """A zip entry for a symbolic link at `name`, whose data is its target."""
    info = zipfile.ZipInfo(name)
    info.external_attr = 0o120777 << 16
    return info


# The default ARM translation package of an x86_64 image (Digitalis, built by the "Translator
# build" workflow). Its system image goes into the system partition
# (ARM_TRANSLATION_DEFAULT_IMAGE), so it is signed and verified with the image, updated with
# it, and shared by every user of the computer. image.json describes it under
# "arm_translation", which is how the host knows the image has one ("system_image" says where).
# The package folder `dsa arm-translation install` takes is also zipped beside the image, so a
# user can install it as their own; the host never downloads the zip. An arm64 image runs ARM
# apps itself, so it never has one.
ARM_TRANSLATION_ZIP = "arm-translation.zip"
ARM_TRANSLATION_MANIFEST = "arm-translation.json"
ARM_TRANSLATION_IMAGE = "system.img"
ARM_TRANSLATION_ABIS = ["arm64-v8a"]
ARM_TRANSLATION_LIBRARY = re.compile(r"^[A-Za-z0-9._-]+\.so$")
EROFS_MAGIC = 0xE0F5E1E2
# The translator lock and patches (dsa/guest/arm-translation) name the package version an image
# made from this checkout takes as its default translator.
sys.path.insert(0, str(REPO / "dsa/guest/arm-translation"))
import digitalis_lock  # noqa: E402


def arm_translation_problems(description, image_head):
    """What the host would refuse in a translation package: its description (the parsed
    arm-translation.json) and the first bytes of its system.img."""
    problems = []
    for key, longest in (("name", 64), ("version", 64)):
        value = description.get(key)
        if not isinstance(value, str) or not value or len(value) > longest or value.strip() != value:
            problems.append(f"the translation package's {key} must have from 1 to {longest} characters")
    library = description.get("library")
    if not isinstance(library, str) or len(library) > 128 or not ARM_TRANSLATION_LIBRARY.match(library):
        problems.append(f"the translation package's bridge library {library!r} is not a library file name")
    if description.get("abis") != ARM_TRANSLATION_ABIS:
        problems.append(f"the translation package translates {description.get('abis')}, not only arm64-v8a")
    license_id = description.get("license", "")
    if not isinstance(license_id, str) or len(license_id) > 128:
        problems.append("the translation package's licence is not a short SPDX expression")
    if len(image_head) < 1028 or int.from_bytes(image_head[1024:1028], "little") != EROFS_MAGIC:
        problems.append(f"the translation package's {ARM_TRANSLATION_IMAGE} is not an erofs image")
    return problems


def arm_translation_version_problems(description, major, lock=None, patches=None):
    """What is wrong with taking the translation package `description` as the default
    translator of an Android `major` image made from this checkout: its version must be the
    one this checkout's translator lock and patches make (digitalis_lock.py version). A
    package built from other sources, such as an older release's or one built before a patch
    to the translator changed, would ship a translator without this commit's fixes, and the
    image's boot checks would report its faults as this commit's."""
    lock = digitalis_lock.LOCK if lock is None else lock
    patches = digitalis_lock.PATCHES if patches is None else patches
    android = f"android{major}"
    try:
        version = digitalis_lock.version_entry(digitalis_lock.load(lock, patches), android)
        expected = digitalis_lock.translator_version(version, patches)
    except digitalis_lock.LockError as e:
        return [f"the translator lock has no build for Android {major}: {e}"]
    found = description.get("version")
    if found == expected:
        return []
    return [f"the ARM translation package is {description.get('name')} {found}, but this checkout's "
            f"translator lock and patches make {expected}, so the package was built from other "
            f"sources and lacks this commit's translator; take the Translator build's "
            f"arm-translation-{android}-{expected}"]


def checked_arm_translation(package, arch, major=None):
    """The description of the translation package folder `package`, once it is one the host
    takes, `arch` is an architecture that needs a translator, and, given the image's Android
    `major`, the package is the one this checkout's translator lock and patches make."""
    if arch != "x86_64":
        raise SystemExit(f"an {arch} image runs ARM apps without a translator, so it takes no "
                         "ARM translation package")
    package = Path(package)
    description = json.loads((package / ARM_TRANSLATION_MANIFEST).read_text())
    with open(package / ARM_TRANSLATION_IMAGE, "rb") as f:
        head = f.read(1028)
    problems = arm_translation_problems(description, head)
    if major is not None:
        problems += arm_translation_version_problems(description, major)
    if problems:
        raise SystemExit("; ".join(problems))
    return description


def default_arm_translation(package, arch, out, major=None):
    """Zips the translation package folder `package` into `out` as the image's default
    translator, and returns what image.json says of it."""
    description = checked_arm_translation(package, arch, major)
    package = Path(package)
    target = Path(out) / ARM_TRANSLATION_ZIP
    with zipfile.ZipFile(target, "w", zipfile.ZIP_STORED) as z:
        z.write(package / ARM_TRANSLATION_MANIFEST, ARM_TRANSLATION_MANIFEST)
        z.write(package / ARM_TRANSLATION_IMAGE, ARM_TRANSLATION_IMAGE)
    return {
        "file": ARM_TRANSLATION_ZIP,
        "size": target.stat().st_size,
        "sha256": sha256(target),
        **{key: description[key] for key in ("name", "version", "library", "abis")},
        "license": description.get("license", ""),
        "system_image": ARM_TRANSLATION_DEFAULT_GUEST_PATH,
        "system_image_sha256": sha256(package / ARM_TRANSLATION_IMAGE),
    }


def check_default_arm_translation(manifest, image_dir):
    """The problems with an image's default translator: an arm64 image has none, and an
    x86_64 one's zip matches image.json and holds a package the host takes."""
    image_dir = Path(image_dir)
    entry = manifest.get("arm_translation")
    arch = manifest.get("arch") or DEFAULT_ARCH
    if arch != "x86_64":
        if entry is not None or (image_dir / ARM_TRANSLATION_ZIP).exists():
            return [f"the {arch} image carries an ARM translation package, which it never uses"]
        return []
    if entry is None:
        return []
    path = image_dir / entry.get("file", "")
    if entry.get("file") != ARM_TRANSLATION_ZIP or not path.is_file():
        return [f"image.json names the ARM translation package {entry.get('file')!r}, which is not beside it"]
    problems = []
    if path.stat().st_size != entry.get("size") or sha256(path) != entry.get("sha256"):
        problems.append(f"{ARM_TRANSLATION_ZIP} does not match image.json")
    with zipfile.ZipFile(path) as z:
        if sorted(z.namelist()) != sorted([ARM_TRANSLATION_MANIFEST, ARM_TRANSLATION_IMAGE]):
            return problems + [f"{ARM_TRANSLATION_ZIP} holds {z.namelist()}, not a package's two files"]
        description = json.loads(z.read(ARM_TRANSLATION_MANIFEST))
        with z.open(ARM_TRANSLATION_IMAGE) as f:
            head = f.read(1028)
    problems += arm_translation_problems(description, head)
    for key in ("name", "version", "library", "abis", "license"):
        if description.get(key, "") != entry.get(key):
            problems.append(f"image.json's ARM translation {key} is not the package's")
    if entry.get("system_image") != ARM_TRANSLATION_DEFAULT_GUEST_PATH:
        problems.append("image.json does not say the default ARM translation package is at "
                        f"{ARM_TRANSLATION_DEFAULT_GUEST_PATH}, so the host never uses it")
    return problems


def check_builtin_arm_translation(manifest, names, read):
    """The problems with the default translator in an image's system partition, given the
    names in its target files and a function that reads one. An x86_64 image that image.json
    says has one carries its system image and properties; any other image carries neither, so
    Android never offers ARM64 without a translator to run it."""
    entry = manifest.get("arm_translation")
    arch = manifest.get("arch") or DEFAULT_ARCH
    inside = [name for name in (ARM_TRANSLATION_DEFAULT_IMAGE, ARM_TRANSLATION_DEFAULT_PROPS) if name in names]
    if arch != "x86_64":
        return [f"the {arch} image's system partition has {name}, but it runs ARM apps without a translator"
                for name in inside]
    if entry is None:
        return [f"the system partition has {name}, which image.json does not describe, so the host never "
                "uses it" for name in inside]
    problems = []
    for name in (ARM_TRANSLATION_DEFAULT_IMAGE, ARM_TRANSLATION_DEFAULT_PROPS):
        if name not in names:
            problems.append(f"{name} is missing, so Android does not translate ARM apps from its first start")
    if ARM_TRANSLATION_DEFAULT_IMAGE in names:
        found = hashlib.sha256(read(ARM_TRANSLATION_DEFAULT_IMAGE)).hexdigest()
        if found != entry.get("system_image_sha256"):
            problems.append(f"{ARM_TRANSLATION_DEFAULT_IMAGE} is not the system image of the package "
                            "image.json describes")
    if ARM_TRANSLATION_DEFAULT_PROPS in names:
        on = ARM_TRANSLATION_PROPS["SYSTEM/etc/dsa/arm-translation-on.prop"].read_bytes()
        if read(ARM_TRANSLATION_DEFAULT_PROPS) != on:
            problems.append("arm-translation-default.prop is not arm-translation-on.prop, so the default "
                            "package is not laid over the system as a user's is")
    return problems


def add_arm_translation_import(text):
    """Returns the product build.prop with the ARM translation import as its last line, so the
    imported properties win over every partition's own."""
    lines = [line for line in text.splitlines() if line.strip() != ARM_TRANSLATION_IMPORT]
    return "\n".join(lines + [ARM_TRANSLATION_IMPORT]) + "\n"


# The patched framework: SurfaceFlinger, libhwui and libEGL with DSA's recovery from a GPU
# device loss, which the "Framework build" workflow builds from the exact source of the
# published build (dsa/guest/framework). They take the place of the build's own files, beside
# that build's libraries, so an image takes them only from a build of the same build number and
# for the same architecture. image.json describes them under "framework", and check-image.py
# finds the same files in the image. SurfaceFlinger then tells the apps about a reset through a
# debug property, which GPU_RESET_POLICY lets it set.
sys.path.insert(0, str(REPO / "dsa/guest/framework"))
import framework_lock  # noqa: E402

FRAMEWORK_MANIFEST = "framework.json"
FRAMEWORK_FILES = list(framework_lock.OUTPUTS)
# services.jar from the same Framework build, built from the published build's source with DSA's
# patches: its window manager gives a dialog in a freeform task no caption bar inset, so the
# dialog is drawn where it takes its taps, and it makes the changes SERVICES_CODE makes to the
# published build's jar. The image takes it in place of the published build's, which it then does
# not edit, and compiles it as it compiles an edited jar. A framework build whose services build
# failed, or from before it, has no services.jar, and the image edits the published build's.
FRAMEWORK_JAVA_FILES = list(framework_lock.JAVA_OUTPUTS)
# framework.jar from the same build, with the change that rebuilds the views of a task set to
# forced system scaling at its new density: it comes with services.jar, whose window manager calls
# it, or not at all. It is on the boot class path, so the image compiles the boot images and
# everything compiled against them again for it (rebuild_boot_images), and it must carry the
# hidden API flags the build encodes into a boot jar's dex.
FRAMEWORK_JAR = framework_lock.FRAMEWORK_JAR
BOOT_CLASS_PATH_JAVA_FILES = [FRAMEWORK_JAR]
GPU_RESET_PROPERTY = "debug.dsa.gpu.resets"
GPU_RESET_RULE = "(allow surfaceflinger debug_prop (property_service (set)))"

# DSA's KeyMint, from the same Framework build: the nonsecure KeyMint service whose root key of
# key blobs comes from the DSA host (dsa-channeld --keymint-key leaves it in
# /dev/dsa_keymint/root_key each boot), with the libssl it needs and the VINTF fragments and
# feature file the KeyMint APEX carries. The image installs them as vendor files and selects no
# KeyMint APEX (bootconfig "none", which apexd takes as "activate none of this module's
# APEXes"), so one KeyMint serves each instance. init starts it as the APEX's service was
# started, under the same name, and in the same domain: its label is the one the APEX gave its
# binary, hal_keymint_default_exec, and hal_keymint_default serves the KeyMint HAL. A framework
# build from before the KeyMint has none of these files, and the image then keeps the APEX.
KEYMINT_FILES = list(framework_lock.KEYMINT_FILES)
KEYMINT_ELF_FILES = list(framework_lock.KEYMINT_OUTPUTS)
KEYMINT_BINARY = framework_lock.KEYMINT_BINARY
KEYMINT_RC = "VENDOR/etc/init/dsa-keymint.rc"
KEYMINT_RC_SOURCE = HERE / "dsa-keymint.rc"
KEYMINT_CONTEXT = "/vendor/bin/hw/dsa-keymint u:object_r:hal_keymint_default_exec:s0"
KEYMINT_APEX_MODULE = "com.android.hardware.keymint"
KEYMINT_APEX_SELECTION = f"androidboot.vendor.apex.{KEYMINT_APEX_MODULE}=none"
# The instances the KeyMint service registers (kmr_hal's ALL_HALS), each of which a fragment must
# declare.
KEYMINT_INSTANCES = [
    ("aidl", "android.hardware.security.keymint", "IKeyMintDevice", "default"),
    ("aidl", "android.hardware.security.keymint", "IRemotelyProvisionedComponent", "default"),
    ("aidl", "android.hardware.security.secureclock", "ISecureClock", "default"),
    ("aidl", "android.hardware.security.sharedsecret", "ISharedSecret", "default"),
]
# The libraries a vendor binary gets from the system partition (the LLNDK) rather than from
# /vendor/lib64, so need not be in the vendor partition.
LLNDK_LIBRARIES = {
    "libc.so", "libm.so", "libdl.so", "liblog.so", "libbinder_ndk.so", "libvndksupport.so",
    "libsync.so", "libnativewindow.so", "libselinux.so", "libcgrouprc.so", "libandroid_net.so",
    "libmediandk.so", "libvulkan.so", "libEGL.so", "libGLESv1_CM.so", "libGLESv2.so",
    "libGLESv3.so", "libstatssocket.so",
}


def framework_has_keymint(names):
    """Whether a framework build's files (their target_files names) carry DSA's KeyMint."""
    return KEYMINT_BINARY in names


def elf_needed(data):
    """The DT_NEEDED entries of a little-endian 64-bit ELF file, or None for anything else."""
    if elf_machine(data[:64]) is None or len(data) < 64:
        return None
    shoff = int.from_bytes(data[0x28:0x30], "little")
    shentsize = int.from_bytes(data[0x3A:0x3C], "little")
    shnum = int.from_bytes(data[0x3C:0x3E], "little")
    sections = []
    for i in range(shnum):
        at = shoff + i * shentsize
        if at + 64 > len(data):
            return None
        kind = int.from_bytes(data[at + 4:at + 8], "little")
        offset = int.from_bytes(data[at + 24:at + 32], "little")
        size = int.from_bytes(data[at + 32:at + 40], "little")
        link = int.from_bytes(data[at + 40:at + 44], "little")
        sections.append((kind, offset, size, link))
    needed = []
    for kind, offset, size, link in sections:
        if kind != 6 or link >= len(sections):  # SHT_DYNAMIC, with its string table
            continue
        strings = sections[link][1]
        for at in range(offset, offset + size, 16):
            tag = int.from_bytes(data[at:at + 8], "little", signed=True)
            if tag == 0:
                break
            if tag == 1:  # DT_NEEDED
                start = strings + int.from_bytes(data[at + 8:at + 16], "little")
                needed.append(data[start:data.index(b"\0", start)].decode(errors="replace"))
    return needed


def keymint_library_problems(binary, vendor_names):
    """The libraries DSA's KeyMint binary needs that neither the vendor partition (by the
    target_files names in `vendor_names`) nor the LLNDK gives it: without one, the linker stops
    it, and Android has no KeyMint."""
    needed = elf_needed(binary)
    if needed is None:
        return ["the KeyMint binary is not an ELF file whose libraries can be read"]
    return [f"the KeyMint binary needs {lib}, which the vendor partition does not carry"
            for lib in needed if lib not in LLNDK_LIBRARIES and f"VENDOR/lib64/{lib}" not in vendor_names]


def bluetooth_library_problems(binary, vendor_names):
    """The libraries DSA's Bluetooth HAL needs that neither the vendor partition (by the
    target_files names in `vendor_names`) nor the LLNDK gives it. It links the platform's
    BoringSSL (libcrypto.so) for LE pairing, which the vendor partition carries in every supported
    release; an image whose vendor partition lacked it would have a HAL the linker stops, and
    Android no Bluetooth."""
    needed = elf_needed(binary)
    if needed is None:
        return ["the Bluetooth HAL is not an ELF file whose libraries can be read"]
    return [f"the Bluetooth HAL needs {lib}, which the vendor partition does not carry"
            for lib in needed if lib not in LLNDK_LIBRARIES and f"VENDOR/lib64/{lib}" not in vendor_names]


# The dxg graphics path, an experiment that is off unless both ends ask for it: Mesa's drivers
# over Direct3D 12 (Dozen for Vulkan, the d3d12 Gallium driver for OpenGL ES), which reach the
# host GPU through the guest kernel's /dev/dxg (Hyper-V GPU paravirtualization) instead of
# through the host renderer. With --dxg-drivers the image carries them beside the host
# renderer's drivers, and the boot picks one: the host puts androidboot.dsa.vulkan=dxg on the
# command line when its gpu_paravirtualization setting is on, and androidboot.dsa.egl=dxg, which
# nothing passes by default, swaps ANGLE for d3d12's OpenGL ES. Without the option the image is
# what it was, and so is any boot that names neither.
#
# The folder holds the four drivers below under these names, and in lib/ any other library they
# need that neither the vendor partition nor the LLNDK gives them. Mesa loads the Direct3D 12
# runtime (libd3d12.so) and DXCore (libdxcore.so) at run time; those are Microsoft's closed
# binaries, built for glibc, so the image never carries them, nor the GPU vendors' user-mode
# drivers from a Windows driver package (DXG_FORBIDDEN).
DXG_DRIVER_FILES = {
    "vulkan.dxg.so": "VENDOR/lib64/hw/vulkan.dxg.so",
    "libEGL_dxg.so": "VENDOR/lib64/egl/libEGL_dxg.so",
    "libGLESv1_CM_dxg.so": "VENDOR/lib64/egl/libGLESv1_CM_dxg.so",
    "libGLESv2_dxg.so": "VENDOR/lib64/egl/libGLESv2_dxg.so",
}
DXG_LIBRARY_DIR = "lib"
# The properties each boot argument selects: the product build.prop imports the file the
# argument names, last but for the Google Play and ARM translation imports, so it wins over
# GRAPHICS_PROPS. The default files say what GRAPHICS_PROPS says.
DXG_PROPS = {
    "SYSTEM/etc/dsa/vulkan-dxg.prop": HERE / "vulkan-dxg.prop",
    "SYSTEM/etc/dsa/vulkan-ranchu.prop": HERE / "vulkan-ranchu.prop",
    "SYSTEM/etc/dsa/egl-dxg.prop": HERE / "egl-dxg.prop",
    "SYSTEM/etc/dsa/egl-angle.prop": HERE / "egl-angle.prop",
}
DXG_IMPORTS = [
    "import /system/etc/dsa/vulkan-${ro.boot.dsa.vulkan:-ranchu}.prop",
    "import /system/etc/dsa/egl-${ro.boot.dsa.egl:-angle}.prop",
]
DXG_FS_CONFIG = [f"system/{name[len('SYSTEM/'):]} 0 0 644 capabilities=0x0" for name in DXG_PROPS]
# The device every graphics client opens, with the label apps may use for a GPU, and ueventd's
# rule that lets them open it. ueventd makes the node as soon as the kernel's driver starts,
# GPU or not; it has nothing to drive until the host assigns the VM a GPU.
DXG_DEVICE_CONTEXT = "/dev/dxg u:object_r:gpu_device:s0"
DXG_UEVENTD = "VENDOR/etc/ueventd.rc"
DXG_UEVENTD_RULE = "/dev/dxg 0666 system graphics"
DXG_UEVENTD_FS_CONFIG = "vendor/etc/ueventd.rc 0 0 644 capabilities=0x0"
# What image.json says of an image with the dxg drivers: the value of each boot argument
# (androidboot.dsa.vulkan, androidboot.dsa.egl) that selects them.
DXG_MANIFEST = {"vulkan": "dxg", "egl": "dxg"}
# What an image must never carry: Microsoft's closed Direct3D 12 runtime and DXCore for Linux
# (WSL's lib folder), and the user-mode drivers GPU vendors put in their Windows driver packages
# for WSL (NVIDIA's, Intel's, AMD's). None of them is open source.
DXG_FORBIDDEN = re.compile(r"^(libd3d12(core)?\.so|libdxcore\.so|libnvwgf2umx\.so|libigd12um\w*\.so"
                           r"|libamdxc\w*\.so|libnvdxdlkernels\.so|libcuda\w*\.so[.\d]*)$")
# The libraries a glibc build needs. Android's linker cannot load a library built against glibc.
GLIBC_LIBRARIES = {
    "libc.so.6", "libm.so.6", "libdl.so.2", "libpthread.so.0", "librt.so.1", "libstdc++.so.6",
    "libgcc_s.so.1", "ld-linux-x86-64.so.2", "ld-linux-aarch64.so.1",
}


def checked_dxg_drivers(folder, arch):
    """The target_files names and bytes of the dxg drivers in `folder` for an image of `arch`.
    Raises ValueError with every problem: a driver missing, a file that is not a 64-bit library
    for `arch`, a library built against glibc, or one of the closed binaries (DXG_FORBIDDEN)."""
    folder = Path(folder)
    machine = ARCHES[arch]["elf_machine"]
    problems = []
    payloads = {}
    sources = {name: folder / name for name in DXG_DRIVER_FILES}
    libraries = folder / DXG_LIBRARY_DIR
    extra = sorted(libraries.iterdir()) if libraries.is_dir() else []
    for path in sorted(folder.rglob("*")):
        if path.is_file() and DXG_FORBIDDEN.match(path.name):
            problems.append(f"{path.relative_to(folder).as_posix()} is a closed Microsoft or GPU vendor "
                            "binary, which a DSA image never carries")
    for name, path in sources.items():
        if not path.is_file():
            problems.append(f"{name} is missing from {folder}")
            continue
        payloads[DXG_DRIVER_FILES[name]] = path.read_bytes()
    for path in extra:
        if not path.is_file() or DXG_FORBIDDEN.match(path.name):
            continue
        if not path.name.endswith(".so"):
            problems.append(f"{DXG_LIBRARY_DIR}/{path.name} is not a shared library")
            continue
        payloads[f"VENDOR/lib64/{path.name}"] = path.read_bytes()
    for name, data in payloads.items():
        found = elf_machine(data[:64])
        if found != machine:
            problems.append(f"{name} is built for ELF machine {found}, not {arch} ({machine})")
            continue
        glibc = sorted(set(elf_needed(data) or []) & GLIBC_LIBRARIES)
        if glibc:
            problems.append(f"{name} needs {', '.join(glibc)}: it is built against glibc, which "
                            "Android's linker cannot load")
    if problems:
        raise ValueError("; ".join(problems))
    return payloads


def dxg_library_problems(payloads, vendor_names):
    """The libraries the dxg drivers need that neither the vendor partition (by the target_files
    names in `vendor_names`), the drivers' own folder, nor the LLNDK gives them."""
    have = set(vendor_names) | set(payloads)
    problems = []
    for name, data in sorted(payloads.items()):
        for lib in elf_needed(data) or []:
            if lib not in LLNDK_LIBRARIES and f"VENDOR/lib64/{lib}" not in have:
                problems.append(f"{name} needs {lib}, which the vendor partition does not carry")
    return problems


def dxg_vendor_file_contexts(payloads):
    """The vendor_file_contexts entries the dxg drivers need: same-process HAL libraries, which
    every app process may load, and the device."""
    entries = []
    for name in sorted(payloads):
        pattern = re.escape(vendor_path(name))
        entries.append((pattern, f"{pattern} u:object_r:same_process_hal_file:s0"))
    return entries + [("/dev/dxg ", DXG_DEVICE_CONTEXT)]


def vendor_path(name):
    """The device path of a vendor target_files name: VENDOR/lib64/x.so is /vendor/lib64/x.so."""
    return "/vendor/" + name[len("VENDOR/"):]


def dxg_vendor_fs_config(payloads):
    """The vendor filesystem configuration of the dxg drivers."""
    return [f"{vendor_path(name)[1:]} 0 0 644 capabilities=0x0" for name in sorted(payloads)]


def add_dxg_imports(text):
    """Returns the product build.prop ending with the dxg imports. add_gapps_import and
    add_arm_translation_import put theirs after it."""
    lines = [line for line in text.splitlines() if line.strip() not in DXG_IMPORTS]
    return "\n".join(lines + DXG_IMPORTS) + "\n"


def add_dxg_ueventd_rule(text):
    """Returns ueventd.rc with the rule that lets graphics clients open /dev/dxg."""
    lines = [line for line in text.splitlines() if line.split()[:1] != ["/dev/dxg"]]
    return "\n".join(lines + [DXG_UEVENTD_RULE]) + "\n"


def selected_vendor_apexes(cmdline):
    """The vendor APEX each module's bootconfig selection names, by module."""
    selected = {}
    for part in cmdline.split():
        if part.startswith("androidboot.vendor.apex.") and "=" in part:
            module, value = part[len("androidboot.vendor.apex."):].split("=", 1)
            selected[module] = value
    return selected


def keymint_problems(manifest, entry, names, read):
    """The problems with DSA's KeyMint in an image whose framework `entry` (image.json's) names
    it: its files are the framework build's, init starts it in the APEX's domain, and no KeyMint
    APEX is active beside it."""
    problems = []
    files = entry.get("files") or {}
    arch = manifest.get("arch") or DEFAULT_ARCH
    machine = ARCHES.get(arch, {}).get("elf_machine")
    for name in KEYMINT_FILES:
        if name not in names:
            problems.append(f"{name} is missing from the image")
            continue
        data = read(name)
        if hashlib.sha256(data).hexdigest() != files.get(name):
            problems.append(f"{name} is not the framework build's file that image.json names, so the "
                            "image's KeyMint is not the one that takes its root key from the host")
        if name in KEYMINT_ELF_FILES and elf_machine(data[:64]) != machine:
            problems.append(f"{name} is built for ELF machine {elf_machine(data[:64])}, not {arch}")
    declared = set()
    for name in KEYMINT_FILES:
        if name.startswith("VENDOR/etc/vintf/") and name in names:
            declared |= vintf_instances(read(name))
    for instance in KEYMINT_INSTANCES:
        if instance not in declared:
            problems.append(f"the KeyMint's fragments do not declare {instance[1]}.{instance[2]}/{instance[3]}, "
                            "so servicemanager refuses it")
    if KEYMINT_RC not in names:
        problems.append(f"{KEYMINT_RC} is missing, so init never starts the KeyMint")
    elif b"/vendor/bin/hw/dsa-keymint" not in read(KEYMINT_RC):
        problems.append(f"{KEYMINT_RC} does not start /vendor/bin/hw/dsa-keymint")
    contexts = "VENDOR/etc/selinux/vendor_file_contexts"
    if contexts in names and KEYMINT_CONTEXT not in read(contexts).decode(errors="replace").splitlines():
        problems.append("the KeyMint binary is not labelled hal_keymint_default_exec, so init does not "
                        "start it in the KeyMint HAL's domain")
    if "META/file_contexts.bin" in names and b"/vendor/bin/hw/dsa-keymint" not in read("META/file_contexts.bin"):
        problems.append("META/file_contexts.bin does not label dsa-keymint, so the vendor image gives it "
                        "another label and init refuses to start it")
    if KEYMINT_BINARY in names:
        problems += keymint_library_problems(read(KEYMINT_BINARY), names)
    cmdline = manifest.get("kernel_cmdline", "")
    selected = selected_vendor_apexes(cmdline)
    if selected.get(KEYMINT_APEX_MODULE) != "none":
        problems.append(f"the kernel command line does not have {KEYMINT_APEX_SELECTION}, so apexd "
                        "activates a KeyMint APEX beside DSA's KeyMint")
    for name in vendor_apex_members(names):
        if apex_module_name(read(name)) != KEYMINT_APEX_MODULE:
            continue
        if KEYMINT_APEX_MODULE not in selected or selected[KEYMINT_APEX_MODULE] == apex_file_stem(name):
            problems.append(f"{name} is active beside DSA's KeyMint")
    return problems


def framework_problems(description, build_id, android_major, arch, read):
    """What makes a framework build's files wrong for an image: its framework.json (parsed),
    the image's build number, Android version and architecture, and a function that returns a
    file's bytes by its target_files name, or None."""
    problems = []
    if description.get("android_major") != android_major:
        problems.append(f"the framework is built for Android {description.get('android_major')}, "
                        f"not {android_major}")
    if description.get("build_id") != build_id:
        problems.append(f"the framework is built from build {description.get('build_id')}, but the "
                        f"image is made from build {build_id}, whose libraries it would run beside")
    if description.get("arch") != arch:
        problems.append(f"the framework is built for {description.get('arch')}, not {arch}")
    files = description.get("files") or {}
    wanted = framework_names(files)
    if sorted(files) != sorted(wanted):
        problems.append(f"the framework has {sorted(files)}, not {sorted(wanted)}")
    machine = ARCHES.get(arch, {}).get("elf_machine")
    for name in wanted:
        entry = files.get(name) or {}
        data = read(name)
        if data is None:
            problems.append(f"the framework's {name} is missing")
            continue
        if len(data) != entry.get("size") or hashlib.sha256(data).hexdigest() != entry.get("sha256"):
            problems.append(f"the framework's {name} is not the file framework.json describes")
        if name in FRAMEWORK_FILES + KEYMINT_ELF_FILES and elf_machine(data[:64]) != machine:
            problems.append(f"the framework's {name} is built for ELF machine {elf_machine(data[:64])}, "
                            f"not {arch} ({machine})")
        if name in FRAMEWORK_JAVA_FILES and not dex_jar(data):
            problems.append(f"the framework's {name} is not a jar with dex code")
        elif name in BOOT_CLASS_PATH_JAVA_FILES and not jar_has_hidden_api_flags(data):
            problems.append(f"the framework's {name} carries no hidden API flags in its dex, so apps could "
                            "reach every hidden API of the framework")
    return problems


def dex_jar(data):
    """Whether `data` is a jar whose classes.dex is a dex file."""
    try:
        with zipfile.ZipFile(io.BytesIO(data)) as z:
            return "classes.dex" in z.namelist() and z.read("classes.dex")[:4] == b"dex\n"
    except zipfile.BadZipFile:
        return False


# The map item a dex file of the boot class path carries its hidden API flags in
# (TYPE_HIDDENAPI_CLASS_DATA_ITEM): the build encodes them into every dex of a boot jar, and ART
# reads them to keep apps away from the framework's hidden API.
DEX_HIDDEN_API_CLASS_DATA = 0xF000


def dex_has_hidden_api_flags(dex):
    """Whether the dex file `dex` has a hidden API class data section in its map list."""
    if len(dex) < 0x38 or dex[:4] != b"dex\n":
        return False
    (map_off,) = struct.unpack_from("<I", dex, 0x34)
    if map_off + 4 > len(dex):
        return False
    (count,) = struct.unpack_from("<I", dex, map_off)
    for i in range(count):
        at = map_off + 4 + 12 * i
        if at + 12 > len(dex):
            return False
        (kind,) = struct.unpack_from("<H", dex, at)
        if kind == DEX_HIDDEN_API_CLASS_DATA:
            return True
    return False


def jar_has_hidden_api_flags(data):
    """Whether every dex file of the jar `data` carries hidden API flags."""
    try:
        with zipfile.ZipFile(io.BytesIO(data)) as z:
            dexes = [n for n in z.namelist() if re.fullmatch(r"classes\d*\.dex", n)]
            return bool(dexes) and all(dex_has_hidden_api_flags(z.read(n)) for n in dexes)
    except zipfile.BadZipFile:
        return False


def framework_names(files):
    """The files a framework build must have, given the names its framework.json lists: the
    framework's (FRAMEWORK_FILES), the KeyMint's when it has any of them (a build from before the KeyMint
    has none), and services.jar when it has it (FRAMEWORK_JAVA_FILES)."""
    names = list(FRAMEWORK_FILES)
    if any(name in KEYMINT_FILES for name in files):
        names += KEYMINT_FILES
    if any(name in FRAMEWORK_JAVA_FILES for name in files):
        names += FRAMEWORK_JAVA_FILES
    return names


def checked_framework(folder, build_id, android_major, arch):
    """The framework build's files in `folder`, by their target_files names, and its
    description, once they are the files of the image's own build and architecture."""
    folder = Path(folder)
    description = json.loads((folder / FRAMEWORK_MANIFEST).read_text())

    def read(name):
        path = folder / name
        return path.read_bytes() if path.is_file() else None

    problems = framework_problems(description, build_id, android_major, arch, read)
    if problems:
        raise SystemExit("; ".join(problems))
    payloads = {name: read(name) for name in framework_names(description["files"])}
    for name in FRAMEWORK_JAVA_FILES:
        if name in payloads:
            payloads[name] = image_services_jar(payloads[name])
    return payloads, description


def framework_entry(description, payloads=None):
    """What image.json says of the framework an image carries: each file's SHA-256 as the image
    has it, which for services.jar is the jar as image_services_jar stores it (from `payloads`,
    what checked_framework returned)."""
    files = {name: description["files"][name]["sha256"] for name in framework_names(description["files"])}
    for name in FRAMEWORK_JAVA_FILES:
        if name in files and payloads is not None and name in payloads:
            files[name] = hashlib.sha256(payloads[name]).hexdigest()
    return {
        "version": description.get("version", ""),
        "build_id": description["build_id"],
        "release": description.get("release", ""),
        "arch": description["arch"],
        "files": files,
    }


def check_framework(manifest, names, read):
    """The problems with the patched framework in an image, given image.json, the names in its
    target files and a function that reads one: each file image.json names is in the image with
    that SHA-256, built from the image's own build for its architecture, SurfaceFlinger may
    tell the apps about a reset, and DSA's KeyMint, when the framework has it, is the one Android
    runs (keymint_problems)."""
    entry = manifest.get("framework")
    if entry is None:
        return []
    problems = []
    source = manifest.get("source", {})
    arch = manifest.get("arch") or DEFAULT_ARCH
    if entry.get("build_id") != source.get("build_id"):
        problems.append(f"the framework is built from build {entry.get('build_id')}, but the image is "
                        f"made from build {source.get('build_id')}")
    if entry.get("arch") != arch:
        problems.append(f"the framework is built for {entry.get('arch')}, not {arch}")
    files = entry.get("files") or {}
    wanted = framework_names(files)
    if sorted(files) != sorted(wanted):
        problems.append(f"image.json's framework names {sorted(files)}, not {sorted(wanted)}")
    if framework_has_keymint(files):
        problems += keymint_problems(manifest, entry, names, read)
    machine = ARCHES.get(arch, {}).get("elf_machine")
    for name in FRAMEWORK_FILES:
        if name not in names:
            problems.append(f"{name} is missing from the image")
            continue
        data = read(name)
        if hashlib.sha256(data).hexdigest() != files.get(name):
            problems.append(f"{name} is not the framework build's file that image.json names, so the "
                            "image does not recover from a GPU device loss")
        if elf_machine(data[:64]) != machine:
            problems.append(f"{name} is built for ELF machine {elf_machine(data[:64])}, not {arch}")
    for name in FRAMEWORK_JAVA_FILES:
        if name not in files:
            continue
        if name not in names:
            problems.append(f"{name} is missing from the image")
        elif hashlib.sha256(read(name)).hexdigest() != files[name]:
            effect = ("an app set to forced system scaling keeps the sizes its views took at the old "
                      "density" if name == FRAMEWORK_JAR else
                      "a dialog in a window is drawn below the place that takes its taps")
            problems.append(f"{name} is not the framework build's file that image.json names, so {effect}")
    policy = "SYSTEM/etc/selinux/plat_sepolicy.cil"
    if policy in names and GPU_RESET_RULE not in read(policy).decode(errors="replace"):
        problems.append(f"SurfaceFlinger may not set {GPU_RESET_PROPERTY}, so the apps never hear of a "
                        "GPU reset")
    return problems


# The user's add-on disk: a read-only disk the host builds and attaches, whose one partition
# (dsa_addons) is an erofs file system holding the add-on images the user installed as plain
# files. The host puts androidboot.dsa.addon_disk=on in the boot's bootconfig only while it
# attaches the disk; the script then mounts it at /mnt/dsa-addons before post-fs-data, where
# the Google Play and ARM translation scripts mount each image from it.
ADDONS_RC = "SYSTEM/etc/init/dsa-addons.rc"
ADDONS_FS_CONFIG = ["system/etc/init/dsa-addons.rc 0 0 644 capabilities=0x0"]
ADDONS_TRIGGER = "on post-fs && property:ro.boot.dsa.addon_disk=on"
ADDONS_MOUNT = ("mount erofs /dev/block/by-name/dsa_addons /mnt/dsa-addons ro nodev nosuid noexec "
                "fscontext=u:object_r:dsa_addons_fs:s0,context=u:object_r:system_file:s0")
# Where each add-on's image is on the mounted disk, and the script that mounts it.
ADDON_IMAGES = {
    "dsa-gapps.rc": "/mnt/dsa-addons/gapps.img",
    "dsa-arm-translation.rc": "/mnt/dsa-addons/arm-translation.img",
}


def addon_disk_problems(names, read):
    """The problems with how an image mounts the user's add-on disk, given the names in its
    target files and a function that reads one: the script is there, mounts the disk read only
    and only when the host says it attached one, before post-fs-data, and the Google Play and ARM
    translation scripts mount each image from it."""
    if ADDONS_RC not in names:
        return [f"{ADDONS_RC} is missing, so the add-ons a user installs are never mounted"]
    problems = []
    rc = read(ADDONS_RC).decode(errors="replace")
    trigger = None
    mounts = []
    for line in rc.splitlines():
        if line.startswith("on "):
            trigger = line.strip()
        elif line.strip().startswith("mount "):
            mounts.append((trigger, line.strip()))
    if mounts != [(ADDONS_TRIGGER, ADDONS_MOUNT)]:
        problems.append("dsa-addons.rc does not mount the add-on disk alone, read only and labelled as "
                        f"system files, at post-fs once the host says it attached one ({ADDONS_MOUNT}), "
                        "so the add-on images are not there when post-fs-data mounts them")
    for rc_name, image in ADDON_IMAGES.items():
        path = f"SYSTEM/etc/init/{rc_name}"
        if path in names and f"mount erofs {image} " not in read(path).decode(errors="replace"):
            problems.append(f"{rc_name} never mounts {image}, so that add-on is not taken from the "
                            "add-on disk")
    return problems


# Apps see the memory the VM may grow to as the device's memory: the VM starts small and grows,
# and apps decide by its size (a game refuses to start under its requirement). The host passes
# that size and the computer's memory in the bootconfig (kernel.dsa_host_memory.total_kb and
# store_total_kb); the kernel shows every app process the first in /proc/meminfo and sysinfo(),
# and the framework's libandroid_runtime answers their ActivityManager.getMemoryInfo with it.
# Google Play sees the computer's memory: it hands a device under 8 GB a Chrome whose browser is
# 32-bit, which this 64-bit only guest cannot start. dsa-channeld names the Play Store's and Play
# services' uids in HOST_MEMORY_PROPERTY and DSA's agent's, which must measure the VM's real
# memory, in HOST_MEMORY_REAL_PROPERTY, and init writes them to the kernel's lists. Only init may
# write the lists and only the daemon may set the properties, so no app can name itself.
HOST_MEMORY_UIDS = "/sys/module/dsa_host_memory/parameters/uids"
HOST_MEMORY_REAL_UIDS = "/sys/module/dsa_host_memory/parameters/real_uids"


def host_memory_action():
    """The init action that hands the daemon's list of Google Play's apps to the kernel."""
    return (f"on property:{HOST_MEMORY_PROPERTY}=*\n"
            f"    write {HOST_MEMORY_UIDS} ${{{HOST_MEMORY_PROPERTY}}}")


def host_memory_real_action():
    """The init action that hands the daemon's list of apps that see the VM's own memory to the
    kernel."""
    return (f"on property:{HOST_MEMORY_REAL_PROPERTY}=*\n"
            f"    write {HOST_MEMORY_REAL_UIDS} ${{{HOST_MEMORY_REAL_PROPERTY}}}")


HOST_MEMORY_RULES = {
    '(genfscon sysfs "/module/dsa_host_memory" (u object_r dsa_sysfs_host_memory ((s0) (s0))))':
        "the kernel's list of apps is plain sysfs, which init may not write",
    "(allow vendor_init dsa_sysfs_host_memory (file (write open getattr)))":
        "init cannot hand the kernel the apps the daemon names",
    "(allow system_server dsa_sysfs_host_memory (file (read open getattr)))":
        "system_server cannot read the memory apps see or the lists, so apps' totalMem stays the VM's",
    "(allow dsa_channeld dsa_host_memory_prop (property_service (set)))":
        "dsa-channeld cannot name the Play Store, Play services and the agent",
}
# The framework's JNI library carries the change that answers getMemoryInfo for the named apps.
HOST_MEMORY_FRAMEWORK_FILE = "SYSTEM/lib64/libandroid_runtime.so"


def host_memory_problems(manifest, names, read):
    """The problems with how an image shows Google Play the computer's memory, given image.json,
    the names in its target files and a function that reads one: init hands the daemon's list of
    apps to the kernel, the property has its type, the policy lets only init write the list,
    only the daemon set the property and system_server read both parameters, and the patched
    libandroid_runtime is the framework build's."""
    problems = []
    rc = read(MEMORY_RC).decode(errors="replace") if MEMORY_RC in names else ""
    if host_memory_action() not in rc.replace("\r\n", "\n"):
        problems.append(f"{MEMORY_RC} does not hand {HOST_MEMORY_PROPERTY} to the kernel ({HOST_MEMORY_UIDS}), "
                        "so Google Play sees the VM's memory and gets a 32-bit Chrome")
    contexts = (read(VENDOR_PROPERTY_CONTEXTS).decode(errors="replace").splitlines()
                if VENDOR_PROPERTY_CONTEXTS in names else [])
    if host_memory_real_action() not in rc.replace("\r\n", "\n"):
        problems.append(f"{MEMORY_RC} does not hand {HOST_MEMORY_REAL_PROPERTY} to the kernel "
                        f"({HOST_MEMORY_REAL_UIDS}), so the agent reports the memory the VM may grow to "
                        "as the guest's")
    for prop, context in ((HOST_MEMORY_PROPERTY, HOST_MEMORY_PROPERTY_CONTEXT),
                          (HOST_MEMORY_REAL_PROPERTY, HOST_MEMORY_REAL_PROPERTY_CONTEXT)):
        if context not in contexts:
            problems.append(f"{VENDOR_PROPERTY_CONTEXTS} does not give {prop} its type, so "
                            "dsa-channeld cannot set it")
    policy_name = "SYSTEM/etc/selinux/plat_sepolicy.cil"
    policy = read(policy_name).decode(errors="replace") if policy_name in names else ""
    for rule, why in HOST_MEMORY_RULES.items():
        if rule not in policy:
            problems.append(f"the SELinux policy lacks {rule}: {why}")
    writers = re.findall(r"\(allow\s+(\S+)\s+dsa_sysfs_host_memory\s+\(\s*file\s+\([^)]*\b(?:write|append)\b",
                         policy)
    for subject in sorted(set(writers) - {"vendor_init"}):
        problems.append(f"{subject} may write the kernel's list of apps that see the computer's memory, "
                        "which only init may")
    setters = re.findall(r"\(allow\s+(\S+)\s+dsa_host_memory_prop\s+\(\s*property_service\s+\([^)]*\bset\b",
                         policy)
    for subject in sorted(set(setters) - {"dsa_channeld"}):
        problems.append(f"{subject} may name the apps that see the computer's memory, which only "
                        "dsa-channeld may")
    framework = (manifest.get("framework") or {}).get("files") or {}
    if framework and HOST_MEMORY_FRAMEWORK_FILE not in framework:
        problems.append(f"the framework build has no {HOST_MEMORY_FRAMEWORK_FILE}, so Google Play's "
                        "ActivityManager totalMem stays the VM's")
    return problems


# Google Play, for a user who installs it (`dsa gapps install`). The host puts
# androidboot.dsa.gapps=on in the boot's bootconfig only while the user has a Google apps image
# installed. The init script then lays the image over /product and /system_ext before the
# zygote starts, and the product build.prop imports the "on" file, whose fingerprint for the
# oem partition (which the image does not have) makes the boot an upgrade, so the package
# manager installs the new system apps for every user and grants their default permissions.
# Without it the "off" file sets nothing. ro.* properties are fixed once read, so this is decided
# at boot.
# Widevine, for a user who installs it (`dsa drm widevine install`). DSA ships none of Google's
# software: the host takes Google's Widevine APEX, unchanged, out of Google's emulator image and
# puts it on the user's add-on disk as widevine.img. The host puts androidboot.dsa.widevine=on in
# the boot's bootconfig only while it is there. The image is then laid over /vendor/apex at
# early-init, before apexd-bootstrap: on Android 17 that one run activates every pre-installed
# APEX, the vendor's included, and apexd at post-fs-data only takes over its mounts, so a module
# laid over later is listed but never activated and its HAL never registers. Only actions in the
# system's init.rc run that early, so dsa-widevine-early.rc is spliced into it, right before
# apexd-bootstrap. With "off", after the user removed it, dsa-widevine.rc removes the device
# certificates the module kept. The image carries the SELinux policy the module's service runs
# under ahead of any install: the vendor policy's own types where it declares them (Cuttlefish's
# does), widevine-hal.cil's where it does not.
WIDEVINE_RC = "SYSTEM/etc/init/dsa-widevine.rc"
WIDEVINE_FS_CONFIG = ["system/etc/init/dsa-widevine.rc 0 0 644 capabilities=0x0"]
INIT_RC = "SYSTEM/etc/init/hw/init.rc"
WIDEVINE_EARLY_RC = HERE / "dsa-widevine-early.rc"
APEXD_BOOTSTRAP = "exec_start apexd-bootstrap"
WIDEVINE_TRIGGER = "on early-init && property:ro.boot.dsa.widevine=on"
# Where the module's image and the add-on disk it comes from are mounted. Both are mounted at
# early-init, before vold starts at early-fs, and vold starts by force-unmounting every mount
# under /mnt except those under the prefixes it keeps (VolumeManager::unmountAll, the same in
# Android 16 and 17). The mounts are under one of those, so vold leaves them alone; at
# /mnt/dsa-widevine SELinux refused vold the unmount, and vold spent about 20 seconds retrying.
WIDEVINE_POINT = "/mnt/vendor/dsa-widevine"
WIDEVINE_DISK_POINT = "/mnt/vendor/dsa-widevine-disk"
VOLD_KEEPS_MOUNTS_UNDER = ("/mnt/vendor", "/mnt/product", "/mnt/installer", "/mnt/androidwritable")
WIDEVINE_OVERLAY = f"mount overlay overlay /vendor/apex ro nodev noexec lowerdir={WIDEVINE_POINT}:/vendor/apex"
# Where the module's image is mounted from: its file on the add-on disk, or its own partition in
# the host's direct-mapped mode.
WIDEVINE_IMAGES = {
    "disk": f"{WIDEVINE_DISK_POINT}/widevine.img",
    "dax": "/dev/block/by-name/dsa_widevine",
}
WIDEVINE_OFF_TRIGGER = "on post-fs-data && property:ro.boot.dsa.widevine=off"
WIDEVINE_RESET = ("exec u:r:dsa_widevine_reset:s0 root root -- /vendor/bin/toybox_vendor rm -rf "
                  "/data/vendor/mediadrm")
# What the vendor policy must label for the module's service, and the lines that label them
# where it has none.
WIDEVINE_HAL_TYPES = ["hal_drm_widevine", "hal_drm_widevine_exec", "mediadrm_vendor_data_file"]
WIDEVINE_FILE_CONTEXTS = [
    (r"/data/vendor/mediadrm", r"/data/vendor/mediadrm(/.*)?  u:object_r:mediadrm_vendor_data_file:s0"),
]
WIDEVINE_INSTANCE = "android.hardware.drm.IDrmFactory/widevine"
WIDEVINE_SERVICE_CONTEXT = f"{WIDEVINE_INSTANCE} u:object_r:hal_drm_service:s0"


def declares_type(policy, name):
    """Whether the CIL text `policy` declares the type `name`."""
    return re.search(rf"\(type {re.escape(name)}\)", policy) is not None


def sensors_wake_lock_policy(plat_policy):
    """The rules that let the sensors HAL hold a wake lock (SENSORS_WAKE_LOCK_POLICY), to add to
    the platform policy `plat_policy`, or nothing when it does not declare sysfs_wake_lock: a
    rule on a type the policy lacks would stop the policy compiling at boot, and the HAL then
    only goes without its wake lock."""
    if not declares_type(plat_policy, "sysfs_wake_lock"):
        return ""
    return "\n" + SENSORS_WAKE_LOCK_POLICY.read_text()


def needs_widevine_hal_policy(vendor_policy):
    """Whether the image must declare the Widevine service's types itself: the vendor policy
    (its text, or None when the image has none) does not."""
    return vendor_policy is None or not all(declares_type(vendor_policy, t) for t in WIDEVINE_HAL_TYPES)


def with_widevine_file_contexts(fc_text):
    """vendor_file_contexts with the label of Widevine's certificate folder, where it has none."""
    lines = fc_text.splitlines()
    for pattern, rule in WIDEVINE_FILE_CONTEXTS:
        if not any(line.startswith(pattern) for line in lines):
            lines.append(rule)
    return "\n".join(lines) + "\n"


def with_widevine_service_context(text):
    """vendor_service_contexts with the label of Widevine's service, where it has none."""
    lines = text.splitlines() if text.strip() else []
    if not any(line.split()[:1] == [WIDEVINE_INSTANCE] for line in lines):
        lines.append(WIDEVINE_SERVICE_CONTEXT)
    return "\n".join(lines) + "\n"


def rc_sections(rc):
    """Each section of an init script, in order: its first line (an action's trigger, a service's
    name) and its command lines."""
    sections = []
    for line in rc.splitlines():
        if line.startswith(("on ", "service ", "import ")):
            sections.append((line.strip(), []))
        elif line.strip() and not line.lstrip().startswith("#") and sections:
            sections[-1][1].append(line.strip())
    return sections


def with_widevine_early(init_rc, fragment=None):
    """The system's init.rc with dsa-widevine-early.rc's actions spliced into its early-init, right
    before apexd-bootstrap. init.rc's early-init action is split there and the fragment's actions
    go between the two halves: init runs one trigger's actions in the order it read them, so they
    run after ueventd has started and before apexd activates the APEXes. An init.rc that has them
    already is returned as it is. One without apexd-bootstrap in its early-init is refused: a
    Widevine module could never be activated on it."""
    if fragment is None:
        fragment = WIDEVINE_EARLY_RC.read_text()
    if WIDEVINE_OVERLAY in init_rc:
        return init_rc
    lines = init_rc.splitlines()
    trigger = None
    at = None
    for index, line in enumerate(lines):
        if line.startswith(("on ", "service ", "import ")):
            trigger = line.strip()
        elif line.strip() == APEXD_BOOTSTRAP and trigger == "on early-init":
            at = index
            break
    if at is None:
        raise ValueError(f'init.rc has no "{APEXD_BOOTSTRAP}" in its early-init, so a Widevine module the '
                         "user installs could never be laid over /vendor/apex before apexd activates it")
    # The comment that explains apexd-bootstrap stays with it.
    while at > 0 and lines[at - 1].lstrip().startswith("#"):
        at -= 1
    spliced = lines[:at] + [""] + fragment.rstrip("\n").splitlines() + ["", "on early-init"] + lines[at:]
    return "\n".join(spliced) + "\n"


def early_mounts_vold_unmounts(sections):
    """The mounts that the init script sections `sections` (as rc_sections gives them, all run
    before vold starts) make under /mnt where vold, when it starts, force-unmounts them: it is
    refused the unmount by SELinux and retries for about 20 seconds, or, where it is allowed,
    takes the mount away from whatever was laid over it."""
    problems = []
    for trigger, commands in sections:
        for command in commands:
            words = command.split()
            if words[:1] != ["mount"] or len(words) < 4:
                continue
            point = words[3]
            if point.startswith("/mnt/") and not point.startswith(VOLD_KEEPS_MOUNTS_UNDER):
                problems.append(f"{trigger}: {point} is mounted before vold starts, under /mnt but not under "
                                f"{', '.join(VOLD_KEEPS_MOUNTS_UNDER)}, so vold force-unmounts it when it starts")
    return problems


def widevine_problems(names, read):
    """The problems with how an image takes the Widevine module a user installs, given the names in
    its target files and a function that reads one: init.rc mounts the module's image and lays it
    over /vendor/apex in its early-init before apexd-bootstrap, only when the host says it is
    installed, and nothing mounts it later; dsa-widevine.rc removes the certificates after it was
    removed; the policy has the image's superblock type and the service's types, and the service's
    name is labelled."""
    if WIDEVINE_RC not in names:
        return [f"{WIDEVINE_RC} is missing, so a Widevine module the user installs is never activated"]
    problems = []
    early = []
    if INIT_RC in names:
        for trigger, commands in rc_sections(read(INIT_RC).decode(errors="replace")):
            if APEXD_BOOTSTRAP in commands:
                break
            if trigger.startswith("on early-init"):
                early.append((trigger, commands))
        else:
            early = []
    if not any(WIDEVINE_OVERLAY in commands for trigger, commands in early if trigger == WIDEVINE_TRIGGER):
        problems.append("init.rc does not lay the module's image over /vendor/apex in its early-init before "
                        f"apexd-bootstrap once the host says it is installed ({WIDEVINE_OVERLAY}), so apexd "
                        "never activates it and its HAL never registers")
    for kind, image in WIDEVINE_IMAGES.items():
        trigger = f"{WIDEVINE_TRIGGER} && property:ro.boot.dsa.widevine_image={kind}"
        if not any(c.startswith(f"mount erofs {image} {WIDEVINE_POINT} ")
                   for t, commands in early if t == trigger for c in commands):
            problems.append(f"init.rc does not mount the module's image ({image}) before apexd-bootstrap "
                            f"when the host says it is there ({kind})")
    problems += early_mounts_vold_unmounts(early)
    for trigger, commands in early:
        if "widevine=on" not in trigger and any("dsa-widevine" in c for c in commands if c.startswith("mount ")):
            problems.append(f"init.rc mounts Widevine's image without the host's word: {trigger}")
    sections = rc_sections(read(WIDEVINE_RC).decode(errors="replace"))
    if any(c.startswith("mount ") for _, commands in sections for c in commands):
        problems.append("dsa-widevine.rc mounts something after apexd-bootstrap, where apexd no longer "
                        "activates what appears in /vendor/apex")
    if WIDEVINE_RESET not in dict(sections).get(WIDEVINE_OFF_TRIGGER, []):
        problems.append("dsa-widevine.rc does not remove the certificates a removed module kept")
    if VENDOR_SERVICE_CONTEXTS in names:
        services = read(VENDOR_SERVICE_CONTEXTS).decode(errors="replace").splitlines()
        if not any(line.split()[:1] == [WIDEVINE_INSTANCE] for line in services):
            problems.append(f"vendor_service_contexts does not label {WIDEVINE_INSTANCE}, so servicemanager "
                            "refuses the module's service")
    policy_name = "SYSTEM/etc/selinux/plat_sepolicy.cil"
    if policy_name in names:
        plat = read(policy_name).decode(errors="replace")
        vendor_name = "VENDOR/etc/selinux/vendor_sepolicy.cil"
        vendor = read(vendor_name).decode(errors="replace") if vendor_name in names else ""
        if not declares_type(plat, "dsa_widevine_fs"):
            problems.append("the policy has no dsa_widevine_fs, so the module's image cannot be mounted")
        for name in WIDEVINE_HAL_TYPES:
            declared = [p for p in (plat, vendor) if declares_type(p, name)]
            if not declared:
                problems.append(f"no policy declares {name}, so Widevine's service cannot start")
            elif len(declared) > 1:
                problems.append(f"{name} is declared twice, so the policy does not compile")
    return problems


GAPPS_RC = "SYSTEM/etc/init/dsa-gapps.rc"
GAPPS_PROPS = {
    "SYSTEM/etc/dsa/gapps-on.prop": HERE / "gapps-on.prop",
    "SYSTEM/etc/dsa/gapps-off.prop": HERE / "gapps-off.prop",
}
GAPPS_IMPORT = "import /system/etc/dsa/gapps-${ro.boot.dsa.gapps:-off}.prop"
# What the "on" file sets so that a privileged permission no list names is logged and granted
# rather than stopping system_server at every boot. The product build.prop imports the file
# last (before only the ARM translation import, which sets no such property), and the product
# partition's properties are read after every other partition's, so this wins over an
# "enforce" set anywhere else.
GAPPS_PRIVAPP_LOG = "ro.control_privapp_permissions=log"
# Google Play services and the Play Store compiled again without an app image, which each of
# their processes would otherwise load into memory of its own (dsa-gapps.rc). The script runs
# as the shell; the agent asks for it through the first property, and init keeps the build's
# app image format in the second while it clears it for the compile (sepolicy/gapps.cil).
GAPPS_COMPILE_SCRIPT = "SYSTEM/etc/dsa/gapps-compile.sh"
GAPPS_COMPILE_PACKAGES = ["com.google.android.gms", "com.android.vending"]
GAPPS_COMPILE_PROPERTY = "vendor.dsa.gapps.compile"
GAPPS_IMAGE_FORMAT_PROPERTY = "vendor.dsa.gapps.appimageformat"
GAPPS_COMPILE_PROPERTY_CONTEXTS = {
    GAPPS_COMPILE_PROPERTY: f"{GAPPS_COMPILE_PROPERTY} u:object_r:dsa_gapps_compile_prop:s0 exact string",
    GAPPS_IMAGE_FORMAT_PROPERTY: f"{GAPPS_IMAGE_FORMAT_PROPERTY} u:object_r:dsa_gapps_compile_prop:s0 exact string",
}
# The agent's requests for the memory of the apps the user uses (dsa-app-memory.rc): a trim
# and a compaction of an app no window of which the user can see (app-trim.sh), and the way
# back, once, for an app an earlier version compiled with speed (app-compile.sh). Both scripts
# run as the shell, which may ask the activity manager and the package manager for them; the
# agent sets the request properties (sepolicy/app-memory.cil).
APP_MEMORY_RC = "SYSTEM/etc/init/dsa-app-memory.rc"
APP_TRIM_SCRIPT = "SYSTEM/etc/dsa/app-trim.sh"
APP_COMPILE_SCRIPT = "SYSTEM/etc/dsa/app-compile.sh"
APP_MEMORY_PROPERTIES = [
    "vendor.dsa.app.trim",
    "vendor.dsa.app.trim.done",
    "vendor.dsa.app.compile",
]
APP_MEMORY_PROPERTY_CONTEXTS = {
    name: f"{name} u:object_r:dsa_app_memory_prop:s0 exact string" for name in APP_MEMORY_PROPERTIES
}
APP_MEMORY_FS_CONFIG = [
    "system/etc/init/dsa-app-memory.rc 0 0 644 capabilities=0x0",
    "system/etc/dsa/app-trim.sh 0 0 644 capabilities=0x0",
    "system/etc/dsa/app-compile.sh 0 0 644 capabilities=0x0",
]
APP_MEMORY_POLICY_FILE = "sepolicy/app-memory.cil"
GAPPS_FS_CONFIG = [
    "system/etc/init/dsa-gapps.rc 0 0 644 capabilities=0x0",
    "system/etc/dsa/gapps-on.prop 0 0 644 capabilities=0x0",
    "system/etc/dsa/gapps-off.prop 0 0 644 capabilities=0x0",
    "system/etc/dsa/gapps-compile.sh 0 0 644 capabilities=0x0",
]


# The folders of /product and /system_ext the init script lays the Google apps image over:
# never a partition's root, whose bin folder holds services that cannot start through an
# overlay. The image the host makes holds every one of them, and the system must too, so each
# overlay finds both layers; the image adds the ones the build leaves out, empty.
GAPPS_PARTITIONS = ["PRODUCT", "SYSTEM_EXT"]
GAPPS_FOLDERS = ["app", "priv-app", "framework", "etc/permissions", "etc/sysconfig",
                 "etc/default-permissions", "etc/preferred-apps"]
GAPPS_PARTITION_FS_CONFIG = {
    "PRODUCT": "META/product_filesystem_config.txt",
    "SYSTEM_EXT": "META/system_ext_filesystem_config.txt",
}


def gapps_folders():
    """The target_files folders (PRODUCT/app, ...) the Google apps are laid over."""
    return [f"{partition}/{folder}" for partition in GAPPS_PARTITIONS for folder in GAPPS_FOLDERS]


def missing_folders(names, folders):
    """The folders of `folders` that no name of a target_files archive is in or names."""
    return [folder for folder in folders
            if not any(name == folder + "/" or name.startswith(folder + "/") for name in names)]


def gapps_folder_problems(names):
    """The folders the Google apps are laid over that an image's target files lack: each one
    lacking fails its overlay, so the Google apps never start."""
    return [f"{folder} is missing, so the Google apps are never laid over /{folder.lower()}"
            for folder in missing_folders(names, gapps_folders())]


def add_gapps_import(text):
    """Returns the product build.prop ending with the Google Play import. The ARM translation
    import goes after it (add_arm_translation_import), as the last line."""
    lines = [line for line in text.splitlines() if line.strip() != GAPPS_IMPORT]
    return "\n".join(lines + [GAPPS_IMPORT]) + "\n"
# The property dsa-channeld sets to have init drop the caches and compact memory, so free
# page reporting hands idle memory back to the host. vendor_property_contexts gives it the
# type the daemon's policy lets it set.
VENDOR_PROPERTY_CONTEXTS = "VENDOR/etc/selinux/vendor_property_contexts"
RECLAIM_PROPERTY = "vendor.dsa.memory.reclaim"
RECLAIM_PROPERTY_CONTEXT = f"{RECLAIM_PROPERTY} u:object_r:dsa_memory_prop:s0 exact bool"
# How many MiB each of the idle reclaim's four zram steps takes; the daemon sets it before the
# reclaim property.
RECLAIM_STEP_PROPERTY = "vendor.dsa.memory.reclaim_step"
RECLAIM_STEP_PROPERTY_CONTEXT = f"{RECLAIM_STEP_PROPERTY} u:object_r:dsa_memory_prop:s0 exact int"
# The gentler property for the gradual trim while apps are open: init reclaims the coldest pages,
# mostly page cache.
TRIM_PROPERTY = "vendor.dsa.memory.trim"
TRIM_PROPERTY_CONTEXT = f"{TRIM_PROPERTY} u:object_r:dsa_memory_prop:s0 exact bool"
# How many MiB the next gradual trim takes; the daemon sets it before the trim property.
TRIM_SIZE_PROPERTY = "vendor.dsa.memory.trim_size"
TRIM_SIZE_PROPERTY_CONTEXT = f"{TRIM_SIZE_PROPERTY} u:object_r:dsa_memory_prop:s0 exact int"
# The swappiness the next gradual trim passes to memory.reclaim (0 while a window is shown, so the
# shown app's memory stays out of zram); the daemon sets it before the trim property.
TRIM_SWAPPINESS_PROPERTY = "vendor.dsa.memory.trim_swappiness"
TRIM_SWAPPINESS_PROPERTY_CONTEXT = f"{TRIM_SWAPPINESS_PROPERTY} u:object_r:dsa_memory_prop:s0 exact int"
# The kernel memory report for the host's diagnostics: dsa-channeld sets this to the time, in
# seconds since 1970, as a collection starts, and dsa-channeld.rc runs the report as root, in
# developer mode or not. Only the daemon and init's own scripts may set dsa_memory_prop.
MEMORY_REPORT_PROPERTY = "vendor.dsa.memory.report"
MEMORY_REPORT_PROPERTY_CONTEXT = f"{MEMORY_REPORT_PROPERTY} u:object_r:dsa_memory_prop:s0 exact int"
# The zram writeback (dsa-channeld.rc): the daemon sets the run's budget, in 4 KiB pages, and
# its age, in seconds, and then the property that has init start the helper, which sets it back
# to 0 when the run is over. init sets how long no app must be open before a writeback and the
# shortest age a page must reach before it is written (dsa-memory.rc), from the boot's
# androidboot values or the defaults, and the daemon reads them. The daemon keeps what it wrote
# today in the persistent property, so a restart of Android does not start a new day's budget.
WRITEBACK_PROPERTY_CONTEXTS = {
    # The run itself has a type of its own, which the run's helper may set back to 0; it may set
    # no other memory property.
    "vendor.dsa.memory.writeback": "vendor.dsa.memory.writeback u:object_r:dsa_memory_writeback_prop:s0 exact bool",
    "vendor.dsa.memory.writeback_pages":
        "vendor.dsa.memory.writeback_pages u:object_r:dsa_memory_prop:s0 exact int",
    "vendor.dsa.memory.writeback_run_age":
        "vendor.dsa.memory.writeback_run_age u:object_r:dsa_memory_prop:s0 exact int",
    "vendor.dsa.memory.writeback_after":
        "vendor.dsa.memory.writeback_after u:object_r:dsa_memory_prop:s0 exact int",
    # The MiB of the second zram device for memory added after boot (dsa-memory.rc); the
    # daemon sets it, and the helper init starts reads it.
    "vendor.dsa.memory.zram_extra":
        "vendor.dsa.memory.zram_extra u:object_r:dsa_memory_prop:s0 exact int",
    "vendor.dsa.memory.writeback_age":
        "vendor.dsa.memory.writeback_age u:object_r:dsa_memory_prop:s0 exact int",
    "persist.vendor.dsa.memory.writeback_day":
        "persist.vendor.dsa.memory.writeback_day u:object_r:dsa_memory_prop:s0 exact string",
}
# init sets this when Android has finished booting, and the daemon tells the host.
BOOT_PROPERTY = "vendor.dsa.boot_completed"
BOOT_PROPERTY_CONTEXT = f"{BOOT_PROPERTY} u:object_r:dsa_boot_prop:s0 exact bool"
# dsa-channeld sets this to 1 while the user's developer mode is on and to 0 when it is off;
# dsa-channeld.rc starts and stops adbd to match.
ADB_PROPERTY = "vendor.dsa.adb"
ADB_PROPERTY_CONTEXT = f"{ADB_PROPERTY} u:object_r:dsa_adb_prop:s0 exact bool"
# dsa-channeld sets these as the host says: which host folders are mounted in the shared
# storage, and the port and token the shared storage is served to the host on.
# dsa-channeld.rc runs the mounts and the server when they change (files.cil).
SHARES_PROPERTY = "vendor.dsa.shares"
SHARES_PROPERTY_CONTEXT = f"{SHARES_PROPERTY} u:object_r:dsa_shares_prop:s0 exact string"
FILES_PROPERTY = "vendor.dsa.files"
FILES_PROPERTY_CONTEXT = f"{FILES_PROPERTY} u:object_r:dsa_files_prop:s0 exact string"
# dsa-channeld sets this to 1 when the host's config turns root elevation on for this boot and
# to 0 when it is off; dsa-channeld.rc starts and stops the elevation helper to match (su.cil).
ROOT_ELEVATION_PROPERTY = "vendor.dsa.root_elevation"
ROOT_ELEVATION_PROPERTY_CONTEXT = f"{ROOT_ELEVATION_PROPERTY} u:object_r:dsa_root_elevation_prop:s0 exact bool"
# dsa-channeld sets this to "on" while the host answers the guest's DNS queries and to "off"
# when it stays unreachable; dsa-channeld.rc has dsa-channeld --dns-redirect send every DNS
# query to the daemon's stub, or stop doing so, to match (channeld.cil).
DNS_PROPERTY = "vendor.dsa.dns"
DNS_PROPERTY_CONTEXT = f"{DNS_PROPERTY} u:object_r:dsa_dns_prop:s0 exact enum on off"
# dsa-channeld counts in this each device port (sound, cameras, sensors, video decoding) the host
# starts listening on; the HALs that reach those ports wait for it to change after a failed
# connection instead of trying again on a timer (channeld.cil).
DEVICE_PORTS_PROPERTY = "vendor.dsa.device_ports"
DEVICE_PORTS_PROPERTY_CONTEXT = f"{DEVICE_PORTS_PROPERTY} u:object_r:dsa_device_ports_prop:s0 exact uint"
# dsa-channeld sets this to "request" when the agent has no Google Services Framework Android ID
# to give; dsa-channeld.rc has dsa-channeld --google-device-id read it from Google Play services'
# files as root and set it to the ID or to "none" (channeld.cil).
GOOGLE_DEVICE_ID_PROPERTY = "vendor.dsa.google_device_id"
GOOGLE_DEVICE_ID_PROPERTY_CONTEXT = f"{GOOGLE_DEVICE_ID_PROPERTY} u:object_r:dsa_google_id_prop:s0 exact string"
# dsa-channeld names the apps that see the computer's memory as the device's (Google Play) in
# this, from the package manager's list, and dsa-memory.rc hands it to the kernel (memory.cil).
HOST_MEMORY_PROPERTY = "vendor.dsa.host_memory.uids"
HOST_MEMORY_PROPERTY_CONTEXT = f"{HOST_MEMORY_PROPERTY} u:object_r:dsa_host_memory_prop:s0 exact string"
# dsa-channeld names the apps that see the VM's own memory (DSA's agent) in this, and
# dsa-memory.rc hands it to the kernel. It shares the type above: only the daemon may set it.
HOST_MEMORY_REAL_PROPERTY = "vendor.dsa.host_memory.real_uids"
HOST_MEMORY_REAL_PROPERTY_CONTEXT = (f"{HOST_MEMORY_REAL_PROPERTY} u:object_r:dsa_host_memory_prop:s0 "
                                     "exact string")
# dsa-channeld sets this to where the memory the host shares for decoded video pictures is in the
# VM ("<address>,<length>"), and dsa-memory.rc hands it to the kernel's driver (memory.cil).
VIDEO_PICTURES_PROPERTY = "vendor.dsa.video_pictures"
VIDEO_PICTURES_PROPERTY_CONTEXT = f"{VIDEO_PICTURES_PROPERTY} u:object_r:dsa_video_pictures_prop:s0 exact string"
# The driver's device, which only the codec HAL may open (codec2.cil): it holds the pictures of
# every app's video. Its type is in memory.cil, which every image carries, so the label is too.
VIDEO_PICTURES_DEVICE_CONTEXT = "/dev/dsa_video_pictures u:object_r:dsa_video_pictures_device:s0"
# dsa-channeld sets this to where the memory the host shares for the PDFs apps print is in the VM
# ("<address>,<length>"), and dsa-memory.rc hands it to the kernel's driver (memory.cil).
PRINT_DOCUMENTS_PROPERTY = "vendor.dsa.print_documents"
PRINT_DOCUMENTS_PROPERTY_CONTEXT = (f"{PRINT_DOCUMENTS_PROPERTY} u:object_r:dsa_print_documents_prop:s0 "
                                    "exact string")
# The driver's device, which only the agent's domain may open (memory.cil): it holds every app's
# printed documents. Its type is in memory.cil, which every image carries, so the label is too.
PRINT_DOCUMENTS_DEVICE_CONTEXT = "/dev/dsa_print_documents u:object_r:dsa_print_documents_device:s0"
# dsa-channeld sets this to where the two regions of the graphics memory the host shares are in
# the VM, and dsa-memory.rc hands it to the kernel's driver (memory.cil).
GRAPHICS_MEMORY_PROPERTY = "vendor.dsa.graphics_memory"
GRAPHICS_MEMORY_PROPERTY_CONTEXT = f"{GRAPHICS_MEMORY_PROPERTY} u:object_r:dsa_graphics_memory_prop:s0 exact string"
# The driver's device, labelled as the GPU is: every process that draws with the GPU maps its own
# host-visible memory from it, and the driver keeps each to the grants the host gave it.
GRAPHICS_MEMORY_DEVICE_CONTEXT = "/dev/dsa_graphics_memory u:object_r:gpu_device:s0"
# Text the guest Vulkan driver carries only when it has the two fixes app processes need: it
# opens its own /proc/self/pagemap while the app is not dumpable (dsa_dirty_pages.h), and it says
# why /dev/dsa_graphics_memory could not be opened (dsa_graphics_memory_device.h).
VULKAN_DRIVER_PAGEMAP_TEXT = b"process made dumpable for the open"
VULKAN_DRIVER_GRAPHICS_DEVICE_TEXT = b"/dev/dsa_graphics_memory could not be opened (No such device"


def graphics_memory_access_problems(plat_sepolicy, vendor_file_contexts, vendor_property_contexts,
                                    vulkan_driver):
    """What keeps app processes from the two paths that take host-visible memory off the
    graphics stream's hashing: the kernel's write protection of the driver's copies, and the
    graphics memory the host shares. Each is a reason an app's driver would fall back."""
    problems = []
    # PAGEMAP_SCAN on the process's own pagemap: the platform allows only FIOCLEX and FIONCLEX
    # on a domain's own /proc files.
    for domain in ("appdomain", "system_server"):
        if not re.search(r"\(allowx\s+" + domain + r"\s+self\s+\(\s*ioctl\s+file\s+\([^)]*\b0x6610\b",
                         plat_sepolicy):
            problems.append(f"the SELinux policy does not let {domain} ask PAGEMAP_SCAN of its own "
                            "/proc/self/pagemap, so its Vulkan driver hashes every mapped copy at each "
                            "submit")
    if not re.search(r'\(genfscon\s+sysfs\s+"/module/dsa_graphics_memory"\s+\(u\s+object_r\s+'
                     r"dsa_sysfs_shared_memory\b", plat_sepolicy):
        problems.append("the SELinux policy does not label the graphics memory driver's parameter, so "
                        "init may not tell the kernel where the host's graphics memory is")
    if GRAPHICS_MEMORY_DEVICE_CONTEXT not in vendor_file_contexts.splitlines():
        problems.append("vendor_file_contexts does not label /dev/dsa_graphics_memory gpu_device, so "
                        "apps may not open it and their host-visible memory is copied through the stream")
    if GRAPHICS_MEMORY_PROPERTY_CONTEXT not in vendor_property_contexts.splitlines():
        problems.append(f"{GRAPHICS_MEMORY_PROPERTY} has no property context, so dsa-channeld cannot say "
                        "where the host's graphics memory is")
    if vulkan_driver is not None:
        if VULKAN_DRIVER_PAGEMAP_TEXT not in vulkan_driver:
            problems.append("the Vulkan driver cannot open /proc/self/pagemap in an app that is not "
                            "dumpable (most apps), so those apps hash every mapped copy at each submit")
        if VULKAN_DRIVER_GRAPHICS_DEVICE_TEXT not in vulkan_driver:
            problems.append("the Vulkan driver predates the graphics memory fixes for apps (it does not "
                            "say why /dev/dsa_graphics_memory could not be opened)")
    return problems


DNS_REDIRECT_SERVICE = "service dsa_dns_redirect /vendor/bin/dsa-channeld --dns-redirect"
DNS_REDIRECT_TRIGGER = f"on property:{DNS_PROPERTY}=*"
# Root elevation's su client. It is a system file, where an app's PATH and the kernel's su
# guard look for su, labelled with a type of its own so the policy lets apps run that file
# alone (su.cil). The label goes in only with the daemon, whose policy declares the type.
PLAT_FILE_CONTEXTS = "SYSTEM/etc/selinux/plat_file_contexts"
SU_CLIENT_BINARY = "SYSTEM/bin/su"
SU_CLIENT_PATH = "/system/bin/su"
SU_CLIENT_CONTEXT = f"{SU_CLIENT_PATH} u:object_r:dsa_su_exec:s0"
# The folder zram's backing file was in, /data/per_boot, until zram got a disk of its own.
# Android's init.rc still removes and makes the folder when each boot completes, and a folder an
# earlier image left behind carries this label: without the type and the label (memory.cil),
# toolbox's rm could not remove that folder, and init.rc's mkdir, finding it with an earlier
# boot's key, would ask for a wipe of the user's data. memory.cil is in every image, so the label
# is too.
ZRAM_BACKING_PATH = "/data/per_boot(/.*)?"
ZRAM_BACKING_CONTEXT = f"{ZRAM_BACKING_PATH} u:object_r:dsa_zram_backing_file:s0"
# zram's backing device: the dm-crypt mapping dsa-channeld --zram-backing lays over the host's
# disk for it (sepolicy/memory.cil). ueventd labels a device-mapper node with the best match
# among its own path (/dev/block/dm-N, dm_device) and its link /dev/block/mapper/<name>, which
# is how apexd's mappings get apex_dm_device, so this exact line gives this one mapping a type
# of its own. The helper may then open it and no other mapping: dm_device is every mapping,
# /data's and the system partitions' among them.
ZRAM_BACKING_DEVICE_PATH = "/dev/block/mapper/dsa-zram-backing"
ZRAM_BACKING_DEVICE_CONTEXT = f"{ZRAM_BACKING_DEVICE_PATH} u:object_r:dsa_zram_backing_device:s0"

# Where the zram backing path's files are, and the type each has on the guest, so the table
# below names the types the image's policy really gives them. A sysfs or proc file's type is
# its genfscon with the longest path that begins its own (zram_backing_label_problems checks
# each against the image's policy):
# - /sys/class/block is sysfs_block on Android 17, and so is each of its entries, a link into
#   /sys/devices ("genfscon sysfs /class/block u:object_r:sysfs_block:s0"). An image whose policy
#   had the helper read it as plain sysfs refused the listing: "avc: denied { read } ...
#   name="block" ... tcontext=u:object_r:sysfs_block:s0" (1.0.1-dev.45). Android 16 has no
#   sysfs_block type and no genfscon for the folder, so there it is plain sysfs, and a rule that
#   names sysfs_block stops its policy compiling ("Failed to resolve allow statement", the first
#   1.0.1 release run). The helper's rules and the checks use the type the image's own policy
#   gives the folder (class_block_type); the table below holds Android 17's.
# - What a link leads to, the disk's folder under /sys/devices/platform/vmbus and its uevent and
#   size, has no genfscon of its own: plain sysfs.
# - /sys/devices/virtual/block itself is plain sysfs too: Android labels "/devices/virtual/block/"
#   with its slash, which only the folder's entries begin with.
CLASS_BLOCK = "/class/block"
CLASS_BLOCK_TYPE = "sysfs_block"
ZRAM_BACKING_LABELS = {
    ("sysfs", CLASS_BLOCK): CLASS_BLOCK_TYPE,
    ("sysfs", f"{CLASS_BLOCK}/sdb1"): CLASS_BLOCK_TYPE,
    ("sysfs", "/devices/platform/vmbus/fd1d2cbd-ce7c-535c-966b-eb5f811c95f0/host0/target0:0:0/"
              "0:0:0:1/block/sdb/sdb1/uevent"): "sysfs",
    ("sysfs", "/devices/virtual/block"): "sysfs",
    ("sysfs", "/devices/virtual/block/zram0/backing_dev"): "sysfs_zram",
    ("sysfs", "/module/page_reporting/parameters/rereport"): "dsa_sysfs_page_reporting",
    ("proc", "/swaps"): "proc_swaps",
    ("proc", "/diskstats"): "proc_diskstats",
}

# What the vendor's file_contexts gives the disks' folders in sysfs, which ueventd applies over
# the genfscon label as each device appears. Cuttlefish, which the image is made from, labels a
# virtio-blk disk's folder sysfs_devices_block on both architectures and on Android 16 and 17
# ("/sys/devices/pci0000:00/0000:00:[0-9a-fA-F]{2}\.[0-7]/virtio[0-9]+/(block|ndbus[0-9]+)(/.*)?"
# on x86_64, the same under /sys/devices/platform/10000.pci on arm64), and leaves Hyper-V's
# vmbus disks alone. The paths are the zram disk's on crosvm (PCI slot 14, Linux and macOS
# hosts) and on Hyper-V. The helper read the virtio ones as plain sysfs until the Image test on
# Linux found zram without a backing device at every boot.
ZRAM_BACKING_FILE_LABELS = {
    "/sys/devices/pci0000:00/0000:00:14.0/virtio6/block/vdf/vdf1/uevent": "sysfs_devices_block",
    "/sys/devices/platform/10000.pci/pci0000:00/0000:00:14.0/virtio6/block/vdf/vdf1/uevent":
        "sysfs_devices_block",
    "/sys/devices/platform/vmbus/fd1d2cbd-ce7c-535c-966b-eb5f811c95f0/host0/target0:0:0/"
    "0:0:0:1/block/sdb/sdb1/uevent": "sysfs",
}

# Every access zram's backing device and its writeback runs make, in order, as (domain, type,
# class, permissions, what): the image check refuses a policy that lacks one, so a rule that is
# missing fails the build instead of a boot on the owner's PC. Rules Android's own policy gives
# every domain (searching /dev and /sys, using init's descriptors) are not listed.
ZRAM_BACKING_ACCESS = [
    # init runs the helper (dsa-memory.rc) in its domain, from the daemon's binary.
    ("init", "dsa_zram_backing", "process", "transition", "init starts dsa-channeld --zram-backing"),
    ("dsa_zram_backing", "dsa_channeld_exec", "file", "entrypoint read open execute map getattr",
     "/vendor/bin/dsa-channeld"),
    ("dsa_zram_backing", "kmsg_device", "chr_file", "write", "its log, stdio_to_kmsg"),
    # The setup finds the host's disk for zram by its partition's name.
    ("dsa_zram_backing", "sysfs_block", "dir", "search read open", "listing /sys/class/block"),
    ("dsa_zram_backing", "sysfs_block", "lnk_file", "read", "/sys/class/block/<name>, a link into /sys/devices"),
    ("dsa_zram_backing", "sysfs", "dir", "search", "/sys/devices/platform/vmbus/... on the way to each disk"),
    ("dsa_zram_backing", "sysfs", "file", "read open getattr", "each block device's uevent and size"),
    # On a Linux or macOS host the disks are virtio-blk on PCI, whose folders the vendor's
    # file_contexts labels sysfs_devices_block (ZRAM_BACKING_FILE_LABELS).
    ("dsa_zram_backing", "sysfs_devices_block", "dir", "search",
     "/sys/devices/pci0000:00/.../virtio<n>/block/... on the way to each virtio disk"),
    ("dsa_zram_backing", "sysfs_devices_block", "file", "read open getattr",
     "each virtio block device's uevent and size"),
    # It reads zram's state and makes the dm-crypt mapping: DM_DEV_CREATE, DM_TABLE_LOAD and
    # DM_DEV_SUSPEND (and DM_DEV_REMOVE on a failure) on the control device, which the kernel
    # allows only with CAP_SYS_ADMIN. The key comes from getrandom(), which opens nothing.
    ("dsa_zram_backing", "sysfs_zram", "dir", "search", "/sys/devices/virtual/block/zram0"),
    ("dsa_zram_backing", "sysfs_zram", "file", "read write open getattr",
     "zram0's backing_dev, disksize, idle, writeback_limit, writeback, bd_stat, mm_stat, compact"),
    ("dsa_zram_backing", "dm_device", "chr_file", "read write open ioctl", "/dev/device-mapper"),
    ("dsa_zram_backing", "self", "capability", "sys_admin", "the device-mapper's calls, pagemap's swap offsets"),
    # It waits for ueventd to make the mapping's node, and names it zram's backing device: the
    # kernel opens the node as the process that wrote backing_dev, for reading and writing.
    ("dsa_zram_backing", "block_device", "dir", "search", "/dev/block"),
    ("dsa_zram_backing", "dsa_zram_backing_device", "blk_file", "getattr read write open",
     "/dev/block/dm-N, the mapping, once ueventd made it"),
    # A writeback run: its budget and age, and the end of the run.
    ("dsa_zram_backing", "dsa_memory_prop", "file", "read open getattr map", "the run's properties"),
    ("dsa_zram_backing", "dsa_memory_writeback_prop", "file", "read open getattr map", "vendor.dsa.memory.writeback"),
    ("dsa_zram_backing", "dsa_memory_writeback_prop", "property_service", "set", "vendor.dsa.memory.writeback=0"),
    ("dsa_zram_backing", "property_socket", "sock_file", "write", "setting a property"),
    ("dsa_zram_backing", "init", "unix_stream_socket", "connectto", "setting a property"),
    # Google Play services' swapped pages stay in zram: the processes, their command lines,
    # maps and pagemaps, and their slots of zram0, read with O_DIRECT.
    ("dsa_zram_backing", "proc", "dir", "search read open", "listing /proc"),
    ("dsa_zram_backing", "domain", "dir", "search", "/proc/<pid>"),
    ("dsa_zram_backing", "domain", "file", "read open", "/proc/<pid>/cmdline, maps and pagemap"),
    ("dsa_zram_backing", "self", "capability", "sys_ptrace", "another user's maps and pagemap"),
    ("dsa_zram_backing", "self", "capability", "dac_read_search",
     "pagemap is mode 0400 and belongs to the app's own user"),
    ("dsa_zram_backing", "proc_swaps", "file", "read open", "/proc/swaps"),
    ("dsa_zram_backing", "swap_block_device", "blk_file", "read open", "/dev/block/zram0"),
    # The end of a run: the backing device's reads, and the free page report.
    ("dsa_zram_backing", "proc_diskstats", "file", "read open", "/proc/diskstats"),
    ("dsa_zram_backing", "dsa_sysfs_page_reporting", "file", "write open",
     "/sys/module/page_reporting/parameters/rereport"),
    # init turns the budget limit on once the swap is on (dsa-memory.rc).
    ("vendor_init", "sysfs_zram", "file", "write open", "zram0's writeback_limit_enable"),
    # The daemon decides when a run is due: it reads zram's state and starts the run.
    ("dsa_channeld", "sysfs_zram", "dir", "search", "/sys/devices/virtual/block/zram0"),
    ("dsa_channeld", "sysfs_zram", "file", "read open getattr", "zram0's backing_dev, mm_stat and bd_stat"),
    ("dsa_channeld", "dsa_memory_prop", "property_service", "set", "the run's budget and age"),
    ("dsa_channeld", "dsa_memory_writeback_prop", "property_service", "set", "the run's start"),
]

# What Android's policy forbids the helper (domain.te's neverallow rules), and the one grant
# that would open every mapping, as (domain, type, class, permissions, why). The image's
# secilc compile and init's at boot both skip neverallow checks (-N), so this is the guard.
ZRAM_BACKING_FORBIDDEN = [
    ("dsa_zram_backing", "block_device", "blk_file", "open read write",
     "neverallow { domain -kernel -init -recovery } block_device:blk_file { open read write }; "
     "dm-crypt opens the host's disk inside the kernel, by its numbers"),
    ("dsa_zram_backing", "self", "capability", "dac_override",
     "neverallow ~dac_override_allowed self:global_capability_class_set dac_override; the helper "
     "writes only what is root's, and reads other users' pagemaps with dac_read_search"),
    ("dsa_zram_backing", "self", "capability", "mknod",
     "neverallow { domain -kernel -init -ueventd -vold -apexd } self:global_capability_class_set "
     "mknod; ueventd makes the mapping's node"),
    ("dsa_zram_backing", "dm_device", "blk_file", "open read write",
     "dm_device is every mapping, /data's among them; the helper's own has dsa_zram_backing_device"),
    ("dsa_zram_backing", "dsa_memory_prop", "property_service", "set",
     "the helper only ends its own run (dsa_memory_writeback_prop); the reclaim, the trim and the "
     "memory report are the daemon's and init's to ask for"),
]


def _allowed(policy, domain, target, cls):
    """The permissions `policy` (CIL) allows `domain` on `target` of `cls`, rule by rule."""
    granted = set()
    rule = re.compile(r"\(allow\s+(\S+)\s+(\S+)\s+\(\s*(\w+)\s+\(([^()]*)\)\s*\)\s*\)")
    for source, kind, klass, perms in rule.findall(policy):
        if (source, kind, klass) == (domain, target, cls):
            granted.update(perms.split())
    return granted


def genfs_label(policy, fs, path):
    """The type `policy` (CIL) gives `path` on the file system `fs` (sysfs, proc), as the kernel
    picks it: the genfscon with the longest path that begins `path`."""
    best = None
    for prefix, kind in re.findall(
            r'\(genfscon\s+' + re.escape(fs) + r'\s+"?([^"\s]+)"?\s+\(\s*u\s+object_r\s+(\S+)', policy):
        if path.startswith(prefix) and (best is None or len(prefix) > len(best[0])):
            best = (prefix, kind)
    return best[1] if best else None


def class_block_type(policy):
    """The type `policy` (CIL) gives /sys/class/block: sysfs_block on Android 17, plain sysfs on
    Android 16, which labels the folder with nothing of its own."""
    return genfs_label(policy, "sysfs", CLASS_BLOCK) or "sysfs"


def memory_policy(plat_policy):
    """sepolicy/memory.cil as the image with the policy `plat_policy` loads it: the helper's
    rules for /sys/class/block name the type that policy gives the folder, since a rule naming a
    type the policy does not declare stops it compiling."""
    text = MEMORY_POLICY.read_text()
    block = class_block_type(plat_policy)
    if block != CLASS_BLOCK_TYPE:
        text = text.replace(f"(allow dsa_zram_backing {CLASS_BLOCK_TYPE} ", f"(allow dsa_zram_backing {block} ")
    return text


def zram_backing_policy_problems(policy):
    """What `policy` (the image's plat_sepolicy.cil, DSA's rules among it) lacks or must not have
    for zram's backing device and its writeback runs to work on an enforcing guest."""
    problems = []
    block = class_block_type(policy)
    for domain, target, cls, perms, what in ZRAM_BACKING_ACCESS:
        if target == CLASS_BLOCK_TYPE:
            target = block
        missing = sorted(set(perms.split()) - _allowed(policy, domain, target, cls))
        if missing:
            problems.append(f"the SELinux policy does not let {domain} {' '.join(missing)} {target} "
                            f"({cls}) for {what}, so zram's backing device does not work")
    for domain, target, cls, perms, why in ZRAM_BACKING_FORBIDDEN:
        found = sorted(set(perms.split()) & _allowed(policy, domain, target, cls))
        if found:
            problems.append(f"the SELinux policy lets {domain} {' '.join(found)} {target} ({cls}), "
                            f"which it must not: {why}")
    if not re.search(r"\(typeattributeset\s+dev_type\s+\([^)]*\bdsa_zram_backing_device\b", policy):
        problems.append("dsa_zram_backing_device is not a dev_type, so ueventd may not make the "
                        "zram backing mapping's node with it")
    return problems


def file_context_label(file_contexts, path):
    """The type the file_contexts text `file_contexts` gives `path`, or None when no line
    matches it. As libselinux does, the line whose expression has the longest fixed start wins,
    and of equally specific lines the last."""
    found, best = None, -1
    for line in file_contexts.splitlines():
        words = line.split()
        if len(words) < 2 or words[0].startswith("#") or words[-1].count(":") < 3:
            continue
        try:
            matched = re.fullmatch(words[0], path)
        except re.error:
            continue
        if matched:
            stem = len(re.split(r"[\.^$?*+|\[({]", words[0], maxsplit=1)[0])
            if stem >= best:
                found, best = words[-1].split(":")[2], stem
    return found


def zram_backing_label_problems(policy, file_contexts=""):
    """Where the image's policy labels a file of zram's backing path otherwise than
    ZRAM_BACKING_LABELS says, or its file_contexts (`file_contexts`, the system's and the
    vendor's) label a disk's folder otherwise than ZRAM_BACKING_FILE_LABELS says, so the rules in
    ZRAM_BACKING_ACCESS would name the wrong type."""
    problems = []
    if file_contexts:
        for path, expected in ZRAM_BACKING_FILE_LABELS.items():
            # A folder no line names keeps its genfscon label, plain sysfs for these.
            found = file_context_label(file_contexts, path) or "sysfs"
            if found != expected:
                problems.append(f"the file contexts label {path} {found}, where the zram backing "
                                f"rules expect {expected}: give the helper's rules the type it has")
    block = class_block_type(policy)
    for (fs, path), expected in ZRAM_BACKING_LABELS.items():
        if expected == CLASS_BLOCK_TYPE:
            expected = block
        found = genfs_label(policy, fs, path) or fs
        if found != expected:
            problems.append(f"the SELinux policy labels {fs} {path} {found}, where the zram backing "
                            f"rules expect {expected}: give the helper's rules the type it has")
    return problems
# The userdebug target_files build ships AOSP's own setuid su at /system/xbin/su (mode 04750,
# root:shell). Even when the kernel's su guard hides its inode in LSM hooks, generic VFS
# permission checks run DAC (generic_permission) before security_inode_permission, so an
# unprivileged app calling access(X_OK) or execve() on that 04750 file gets EACCES from DAC
# before the guard's hook can return ENOENT. It is dropped from the image.
AOSP_XBIN_SU_BINARY = "SYSTEM/xbin/su"
# The elevation helper: the daemon's program in a mode of its own, and the sockets init makes
# in /dev/socket when it starts it. su connects on the first, dsa-channeld on the second.
SU_HELPER_SERVICE = "service dsa_su /vendor/bin/dsa-channeld --su-relay"
SU_SOCKET = "/dev/socket/dsa_su"
SU_RELAY_SOCKET = "/dev/socket/dsa_su_relay"
SU_SOCKET_CONTEXTS = [
    (r"/dev/socket/dsa_su ", r"/dev/socket/dsa_su u:object_r:dsa_su_socket:s0"),
    (r"/dev/socket/dsa_su_relay ", r"/dev/socket/dsa_su_relay u:object_r:dsa_su_relay_socket:s0"),
]
# Features the VM lacks; SystemConfig drops them wherever else they are declared.
UNAVAILABLE_FEATURES = "VENDOR/etc/permissions/dsa-unavailable-features.xml"

# The guest's control channel daemon, its init script, and the policy that gives it a domain
# of its own: the one that may read the boot's secret from /proc/bootconfig.
CHANNELD_BINARY = "VENDOR/bin/dsa-channeld"
CHANNELD_RC = "VENDOR/etc/init/dsa-channeld.rc"
CHANNELD_CONTEXT = "/vendor/bin/dsa-channeld u:object_r:dsa_channeld_exec:s0"
# /data's partition, which dsa-channeld reads (its group descriptors) and dsa-channeld
# --data-itable changes before /data is mounted (dsa-channeld.rc). ueventd gives the device node the
# label of its by-name link. A build whose vendor file_contexts already names the link keeps its
# own line (a second one for the same path would conflict); one that has none gets this, since the
# node would otherwise be block_device, which Android keeps to the kernel, init and recovery.
USERDATA_DEVICE_CONTEXT = "/dev/block/by-name/userdata u:object_r:userdata_block_device:s0"
# The binder service the daemon serves the agent and the hwcomposer through: the vendor
# manifest declares it, which servicemanager requires of a VINTF-stable service, and
# vendor_service_contexts gives it the label the policy grants on.
CHANNEL_INSTANCE = "io.github.thisisthepy.dsa.channel.IChannel/default"
CHANNEL_MANIFEST = "VENDOR/etc/vintf/manifest/dsa-channel.xml"
VENDOR_SERVICE_CONTEXTS = "VENDOR/etc/selinux/vendor_service_contexts"
CHANNEL_SERVICE_CONTEXT = f"{CHANNEL_INSTANCE} u:object_r:dsa_channel_service:s0"
# KeyMint's root key from the host: dsa-channeld --keymint-key, which dsa-channeld.rc defines,
# writes it to a tmpfs folder that a system script makes and starts it for on init (as init:
# a vendor script's mkdir runs as vendor_init). The folder's label lets only KeyMint's domain
# read the key (channeld.cil).
KEYMINT_KEY_RC = "SYSTEM/etc/init/dsa-keymint-key.rc"
KEYMINT_KEY_SERVICE = "service dsa_keymint_key /vendor/bin/dsa-channeld --keymint-key"
KEYMINT_KEY_DIR = "/dev/dsa_keymint"
# First stage init leaves /proc/bootconfig 0440 root root and init.rc gives it to the system
# group only on boot, after KeyMint needs its key, so the KeyMint script does it first.
KEYMINT_BOOTCONFIG_CHOWN = "    chown root system /proc/bootconfig"
KEYMINT_KEY_CONTEXT = f"{KEYMINT_KEY_DIR}(/.*)? u:object_r:dsa_keymint_key_file:s0"
# The root certificates a user or administrator added to the host, among Android's system
# certificates: a system script (as init, which alone may mount over a system folder) makes a
# tmpfs folder, runs dsa-channeld --cacerts-setup (dsa-channeld.rc) to copy Android's two
# certificate folders into it, and binds each copy over the original before the zygote starts.
# The daemon then adds the host's roots there. The folder's label lets the daemon write in it
# and every domain read it (cacerts.cil).
CACERTS_RC = "SYSTEM/etc/init/dsa-cacerts.rc"
CACERTS_SERVICE = "service dsa_cacerts_setup /vendor/bin/dsa-channeld --cacerts-setup"
CACERTS_DIR = "/dev/dsa_cacerts"
CACERTS_CONTEXT = f"{CACERTS_DIR}(/.*)? u:object_r:dsa_cacerts_file:s0"
CACERTS_SCRIPT = [
    "on post-fs-data",
    f"    mkdir {CACERTS_DIR} 0755 system system",
    "    exec_start dsa_cacerts_setup",
    f"    mount none {CACERTS_DIR}/conscrypt /apex/com.android.conscrypt/cacerts bind",
    f"    mount none {CACERTS_DIR}/system /system/etc/security/cacerts bind",
]
# The agent: a privileged app in system_ext, signed with the platform key, which reports
# each app task to the host and starts and ends tasks for it. The framework refuses to boot
# when a privileged app requests a privileged permission its allowlist does not grant.
AGENT_APK = "SYSTEM_EXT/priv-app/DsaAgent/DsaAgent.apk"
AGENT_PERMISSIONS = "SYSTEM_EXT/etc/permissions/privapp-permissions-dsa-agent.xml"
AGENT_PERMISSIONS_SOURCE = REPO / "dsa/guest/agent/privapp-permissions-dsa-agent.xml"
# The runtime permissions the framework grants the agent from the first boot: the storage
# ones, without which Android does not let an installer write an app's folder under
# Android/obb/, where the agent puts the expansion files of the apps the host installs.
AGENT_DEFAULT_PERMISSIONS = "SYSTEM_EXT/etc/default-permissions/default-permissions-dsa-agent.xml"
AGENT_DEFAULT_PERMISSIONS_SOURCE = REPO / "dsa/guest/agent/default-permissions-dsa-agent.xml"
# The agent's system configuration: Android's backup manager uses a backup transport only when
# a sysconfig file lists it, so this one names the agent's, which keeps app data in the host's
# backup folder.
AGENT_SYSCONFIG = "SYSTEM_EXT/etc/sysconfig/sysconfig-dsa-agent.xml"
AGENT_SYSCONFIG_SOURCE = REPO / "dsa/guest/agent/sysconfig-dsa-agent.xml"
AGENT_APKCERTS = (
    'name="DsaAgent.apk" certificate="build/make/target/product/security/platform.x509.pem" '
    'private_key="build/make/target/product/security/platform.pk8" partition="system_ext"'
)
# The default apps (dsa/apps/apps.json): a clock, a gallery, a camera, a music player, a
# calculator and a recorder from LineageOS, and AOSP's file manager (DocumentsUI), each built
# from its pinned source with DSA's design and patched to the AOSP app's package name, so it
# stands where the AOSP app stood and apps that ask for that app by name find it. Each one the
# build already has (the AOSP clock, camera and calculator, and the published DocumentsUI) is
# taken out, or for DocumentsUI replaced in place. Calendar stays out (UNNEEDED_APPS).
DEFAULT_APPS_SOURCE = REPO / "dsa/apps/apps.json"
DEFAULT_APPS_SCRIPT = REPO / "dsa/apps/apps.py"
# Every default app starts not stopped (Android otherwise keeps a preinstalled app from
# receiving broadcasts, its clock alarms among them, until it is first opened) and is installed
# for every full user and profile but a clone profile, as LineageOS installs them; the clock
# may also run its alarms while the guest saves power.
DEFAULT_APPS_SYSCONFIG = "SYSTEM/etc/sysconfig/dsa-default-apps.xml"
# The runtime permissions the framework grants a default app from the first boot (the clock's
# notifications, which its alarms and timers show).
DEFAULT_APPS_PERMISSIONS = "SYSTEM/etc/default-permissions/dsa-default-apps.xml"
# The certificates apkcerts.txt names a default app's signing by: testkey, which the image's
# key folder replaces with its release key, unless apps.json names another (DocumentsUI needs
# the platform key for the system interfaces it uses).
DEFAULT_APP_CERTIFICATE = "build/make/target/product/security/{}.x509.pem"
DEFAULT_APP_PRIVATE_KEY = "build/make/target/product/security/{}.pk8"


def image_apps():
    """Every app apps.json lists: the default apps and the system screens."""
    return json.loads(DEFAULT_APPS_SOURCE.read_text(encoding="utf-8"))["apps"]


# The roles of the apps that stand in place of a published app of the same name and keep the
# build's own configuration: the system screens, and the apps of the platform's modules that DSA
# patches (the Bluetooth module's app).
IN_PLACE_ROLES = ("system", "module")


def default_apps():
    """The default apps apps.json lists (a clock, a gallery and the rest), not the system screens
    or the module apps."""
    return [app for app in image_apps() if app.get("role") not in IN_PLACE_ROLES]


# The system screens apps.json lists (role "system"): Settings, PermissionController,
# PackageInstaller and the share sheet (IntentResolver), each built in the Framework build's
# tree from the image's own pin with DSA's design, in place of the published app. They keep
# their AOSP names, packages and configuration; only the APK changes. PermissionController is
# inside the permission APEX, so its "image" path is the APEX's followed by the APK's name, and
# make-image.py puts it into the APEX's payload (edit_permission_apex).
def system_screen_apps():
    """The system screens apps.json lists."""
    return [app for app in image_apps() if app.get("role") == "system"]


def in_apex(app):
    """Whether `app` is inside an APEX (PermissionController) rather than an APK of its own."""
    return "apex" in app["build"]


# The apps of the platform's modules apps.json lists (role "module"): the Bluetooth module's
# app, built in the Framework build's tree from the image's own pin with DSA's patches, which
# hand the stack's GATT server database to the guest's Bluetooth HAL and show the host's
# connected audio devices to apps as connected. It is inside the Bluetooth APEX, so its "image"
# path is the APEX's followed by the APK's name, and make-image.py puts it into the APEX's
# payload in place of the published APK (edit_apex_app).
def module_apps():
    """The module apps apps.json lists."""
    return [app for app in image_apps() if app.get("role") == "module"]


def apex_members(app):
    """The target_files names the APEX of `app`, an app inside an APEX, may have: compressed
    or not."""
    apex = app["build"]["apex"]
    return [f"SYSTEM/apex/{apex}.apex", f"SYSTEM/apex/{apex}.capex"]


def apex_app_for(name, apps):
    """The (app, APK) of `apps`, a map from an app's image path to the app and its APK built from
    dsa/apps, whose APEX the target_files member `name` is, or None."""
    for app, apk in apps.values():
        if name in apex_members(app):
            return app, apk
    return None


# Where the permission APEX's PermissionController goes in the default apps' payloads.
PERMISSION_CONTROLLER_IMAGE = "SYSTEM/apex/com.android.permission.apex/PermissionController.apk"


def _apps_script():
    spec = importlib.util.spec_from_file_location("dsa_apps", DEFAULT_APPS_SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def default_app_provenance(app, android):
    """What `app` must be built from: its pin and the SHA-256 of each patch and design file
    dsa/apps has now (apps.py's record of a build, without the APK's names)."""
    return _apps_script().provenance(app, android)


def replaced_by_default_apps(name, apps=None):
    """Whether a target_files member belongs to an AOSP app a default app takes the place of:
    one of the apps it replaces, or the build's own compiled code of a default app that is
    replaced in place (DocumentsUI), which was made for the build's dex and not for ours."""
    for app in apps if apps is not None else default_apps():
        if any(f"/{replaced}/" in name for replaced in app["replaces"]):
            return True
        if name.startswith(f"{Path(app['image']).parent.as_posix()}/oat/"):
            return True
    return False


def load_default_apps(folder, android):
    """The APKs of the default apps in `folder` (apps.py build and record leave each as
    <image file name> with <app>.json beside it), by their target_files names, and their
    records. Refuses a folder that lacks an app or has one built from another pin or other
    patches than dsa/apps has now: the image would carry an app whose design or package name
    is not the one this repository makes."""
    folder = Path(folder)
    payloads, records, problems = {}, [], []
    for app in image_apps():
        record_path = folder / f"{app['name']}.json"
        if not record_path.is_file():
            allowed_missing = [name.strip() for name in os.environ.get("DSA_ALLOW_MISSING_DEFAULT_APPS", "").split(",") if name.strip()]
            if "*" in allowed_missing or app["name"] in allowed_missing:
                # A fork without the AOSP tree the framework build uses: the image keeps the
                # build's own app in its place.
                continue
            problems.append(f"{folder} has no {record_path.name}, so the image would have no {app['label']} app")
            continue
        record = json.loads(record_path.read_text())
        wanted = default_app_provenance(app, android)
        built = {key: record.get(key) for key in wanted}
        if built != wanted:
            allowed = [name.strip() for name in os.environ.get("DSA_ALLOW_DEFAULT_APP_MISMATCH", "").split(",") if name.strip()]
            if "*" in allowed or app["name"] in allowed:
                # A fork building an image before the framework build has caught up: take the
                # app it has, keeping the record it was built with.
                pass
            else:
                changed = sorted(key for key in wanted if built[key] != wanted[key])
                problems.append(f"{app['name']} was built from another {', '.join(changed)} than dsa/apps has now")
                continue
        apk = folder / record["apk"]
        if not apk.is_file():
            problems.append(f"{folder} has no {record['apk']}, the {app['label']} app its record names")
            continue
        payloads[app["image"]] = apk.read_bytes()
        records.append({**(wanted if built == wanted else built), "image": app["image"]})
    if problems:
        raise ValueError("; ".join(problems))
    return payloads, records


def default_apps_sysconfig(apps):
    """The system configuration of the default apps (DEFAULT_APPS_SYSCONFIG)."""
    lines = ['<?xml version="1.0" encoding="utf-8"?>', "<config>"]
    for app in apps:
        lines.append(f'    <initial-package-state package="{app["package"]}" stopped="false" />')
        lines.append(f'    <install-in-user-type package="{app["package"]}">')
        lines.append('        <install-in user-type="FULL" />')
        lines.append('        <install-in user-type="PROFILE" />')
        lines.append('        <do-not-install-in user-type="android.os.usertype.profile.CLONE" />')
        lines.append("    </install-in-user-type>")
        lines += [f"    {line}" for line in app.get("sysconfig", [])]
    lines.append("</config>")
    return "\n".join(lines) + "\n"


def default_apps_permissions(apps):
    """The runtime permissions granted to the default apps (DEFAULT_APPS_PERMISSIONS)."""
    lines = ['<?xml version="1.0" encoding="utf-8"?>', "<exceptions>"]
    for app in apps:
        if not app.get("default_permissions"):
            continue
        lines.append(f'    <exception package="{app["package"]}">')
        lines += [f'        <permission name="{p}" fixed="false" />' for p in app["default_permissions"]]
        lines.append("    </exception>")
    lines.append("</exceptions>")
    return "\n".join(lines) + "\n"


def default_app_apkcerts(app):
    """The apkcerts.txt line that has signing give a default app its certificate."""
    key = app.get("certificate", "testkey")
    partition = app["image"].split("/", 1)[0].lower()
    return (f'name="{Path(app["image"]).name}" certificate="{DEFAULT_APP_CERTIFICATE.format(key)}" '
            f'private_key="{DEFAULT_APP_PRIVATE_KEY.format(key)}" partition="{partition}"')


def fs_config_path(name):
    """The filesystem_config.txt path of a target_files member: its partition folder in lower
    case (SYSTEM/ is system/) and the rest exactly as it is. mkfs.erofs looks paths up with
    their case, so system/app/dsacalculator does not match system/app/DsaCalculator and the
    image fails to build."""
    partition, _, rest = name.partition("/")
    return f"{partition.lower()}/{rest}" if rest else partition.lower()


def default_apps_fs_config(apps):
    """The filesystem_config.txt lines of the default apps' folders, APKs and configuration."""
    lines = []
    for app in apps:
        folder = fs_config_path(Path(app["image"]).parent.as_posix())
        lines.append(f"{folder} 0 0 755 capabilities=0x0")
        lines.append(f"{fs_config_path(app['image'])} 0 0 644 capabilities=0x0")
    lines.append(f"{fs_config_path(DEFAULT_APPS_SYSCONFIG)} 0 0 644 capabilities=0x0")
    lines.append(f"{fs_config_path(DEFAULT_APPS_PERMISSIONS)} 0 0 644 capabilities=0x0")
    return lines


def apk_manifest_package(apk):
    """The package name in an APK's compiled AndroidManifest.xml."""
    with zipfile.ZipFile(io.BytesIO(apk)) as z:
        axml = z.read("AndroidManifest.xml")
    file_type, file_header, _ = struct.unpack_from("<HHI", axml, 0)
    if file_type != XML_FILE:
        raise ValueError("not a compiled Android XML file")
    strings = []
    offset = file_header
    while offset < len(axml):
        chunk_type, header_size, size = struct.unpack_from("<HHI", axml, offset)
        if chunk_type == XML_STRING_POOL:
            strings = xml_strings(axml, offset)
        elif chunk_type == XML_START_ELEMENT:
            tag, attributes = _xml_element(axml, offset, header_size, strings)
            return attributes.get("package") if tag == "manifest" else None
        offset += size
    return None


def default_apps_problems(names, read, records, android):
    """What is wrong with the default apps of a signed target_files whose members are `names`
    and read with `read`: an app missing or under another package name than the AOSP one it
    takes, an app built from another pin or other patches than dsa/apps has now (`records`,
    image.json's "default_apps"), or an AOSP app it replaces, or Calendar, still there."""
    problems = []
    names = set(names)
    recorded = {r.get("name"): r for r in records or []}
    apps = default_apps()
    for app in apps:
        label, path = app["label"], app["image"]
        if path not in names:
            problems.append(f"{path} is missing, so the image has no {label} app")
            continue
        try:
            package = apk_manifest_package(read(path))
        except (ValueError, KeyError, zipfile.BadZipFile) as e:
            problems.append(f"{path} has no readable manifest ({e})")
            continue
        if package != app["package"]:
            problems.append(f"{path} is {package}, not {app['package']}, so apps that ask for the "
                            f"{label} app by its AOSP name do not find it")
        wanted = default_app_provenance(app, android)
        record = recorded.get(app["name"])
        if record is None:
            allowed_missing = [name.strip() for name in os.environ.get("DSA_ALLOW_MISSING_DEFAULT_APPS", "").split(",") if name.strip()]
            if "*" in allowed_missing or app["name"] in allowed_missing:
                # A fork without the AOSP tree keeps the build's own app, which the image does
                # not claim to have built.
                continue
            problems.append(f"image.json does not say what the {label} app was built from")
        elif {key: record.get(key) for key in wanted} != wanted:
            allowed = [name.strip() for name in os.environ.get("DSA_ALLOW_DEFAULT_APP_MISMATCH", "").split(",") if name.strip()]
            if "*" in allowed or app["name"] in allowed:
                continue
            problems.append(f"the {label} app was built from another source or other patches than dsa/apps has now")
    for name in sorted(names):
        if name.endswith(".apk") and (replaced_by_default_apps(name, apps) or "/Calendar/" in name):
            problems.append(f"{name} is still in the image, beside the default app that replaces it")
    return problems


def system_screen_override_problems():
    """What in the image would override what the patched SettingsLib owns
    (SOURCE_OWNED_SETTINGSLIB): a Settings or PermissionController overlay resource, or a
    compiled edit of PermissionController.apk, that replaces one of them."""
    owned = set(SOURCE_OWNED_SETTINGSLIB)
    problems = [f"DsaSettingsOverlay.apk replaces {name}, which the patched SettingsLib owns"
                for name in sorted(owned & set(settings_overlay_map()))]
    overlay_files = settings_overlay_files()
    for path in sorted(overlay_files):
        parts = path.split("/")
        if len(parts) == 3 and parts[0] == "res":
            kind = parts[1].split("-")[0]
            if f"{kind}/{Path(parts[2]).stem}" in owned:
                problems.append(f"DsaSettingsOverlay.apk has {path}, which the patched SettingsLib owns")
        if path.endswith(".xml") and path.startswith("res/values"):
            for name in re.findall(r'<(?:dimen|color|style) name="([^"]+)"', overlay_files[path]):
                for kind in ("dimen", "color", "style"):
                    if f"{kind}/{name}" in owned and f'<{kind} name="{name}"' in overlay_files[path]:
                        problems.append(f"DsaSettingsOverlay.apk sets {kind}/{name} in {path}, which the "
                                        "patched SettingsLib owns")
    for xml in permission_controller_edits():
        kind_folder, name = xml.split("/")[1], Path(xml).stem
        if f"{kind_folder.split('-')[0]}/{name}" in owned:
            problems.append(f"PermissionController.apk's {xml} is edited, which the patched SettingsLib owns")
    for overlay in DESIGN_OVERLAYS:
        if overlay == "DsaPermissionControllerOverlay.apk":
            for name in sorted(owned & set(design_overlay_resources(overlay)[1])):
                problems.append(f"{overlay} replaces {name}, which the patched SettingsLib owns")
    return problems


def system_screens_problems(names, read, records, android):
    """What is wrong with the system screens and the module apps of a signed target_files whose
    members are `names` and read with `read`: one missing or under another package, or built from
    another pin or other patches than dsa/apps has now (`records`, image.json's "default_apps"),
    so the image would show the published AOSP screen and not DSA's design, or carry the
    published Bluetooth app, which hands the controller no GATT database. PermissionController
    and the Bluetooth app are inside APEXes, which take otatools to open, so for them the APEX
    must be there and the record must match."""
    problems = []
    names = set(names)
    recorded = {r.get("name"): r for r in records or []}
    for app in system_screen_apps() + module_apps():
        screens = app.get("role") == "system"
        label = f"{app['label']} screens" if screens else f"{app['label']} app"
        were = "were" if screens else "was"
        if in_apex(app):
            if not any(apex in names for apex in apex_members(app)):
                apex = "permission" if app["build"]["apex"] == "com.android.permission" else app["label"]
                problems.append(f"the image has no {apex} APEX, so it has no {label}")
        elif app["image"] not in names:
            problems.append(f"{app['image']} is missing, so the image has no {label}")
            continue
        else:
            try:
                package = apk_manifest_package(read(app["image"]))
            except (ValueError, KeyError, zipfile.BadZipFile) as e:
                problems.append(f"{app['image']} has no readable manifest ({e})")
                continue
            if package != app["package"]:
                problems.append(f"{app['image']} is {package}, not {app['package']}")
        wanted = default_app_provenance(app, android)
        record = recorded.get(app["name"])
        if record is None:
            allowed_missing = [name.strip() for name in os.environ.get("DSA_ALLOW_MISSING_DEFAULT_APPS", "").split(",") if name.strip()]
            if "*" in allowed_missing or app["name"] in allowed_missing:
                continue
            problems.append(f"image.json does not say what the {label} {were} built from, so the "
                            "image may carry the published AOSP app without DSA's changes")
        elif {key: record.get(key) for key in wanted} != wanted:
            allowed = [name.strip() for name in os.environ.get("DSA_ALLOW_DEFAULT_APP_MISMATCH", "").split(",") if name.strip()]
            if "*" in allowed or app["name"] in allowed:
                continue
            problems.append(f"the {label} {were} built from another source or other patches than "
                            "dsa/apps has now")
    return problems


# A static overlay of framework settings, built with aapt2 against the image's own
# framework-res. The tap timeout is how long a view inside anything that scrolls waits before
# it shows that it is pressed, in case the touch turns into a scroll: 100 ms by default, and
# every list row, Settings' included, is inside a RecyclerView. A mouse press is never the
# start of a scroll, and the pressed ripple then starts 100 ms after the click. At 0 a touch
# that becomes a scroll shows the row pressed until it moves past the touch slop.
FRAMEWORK_OVERLAY_APK = "VENDOR/overlay/DsaFrameworkOverlay.apk"
FRAMEWORK_OVERLAY_PACKAGE = "io.github.thisisthepy.dsa.overlay.framework"
# The activity manager's cached process limit when the device configuration sets none: 8, not
# Android 17's 1024, so a phone's dozens of cached processes do not hold memory the host would
# get back. Android 17 reads the limit from the device configuration
# (activity_manager/max_cached_processes, which the agent sets to the same value) and else from
# this resource; the global setting activity_manager_constants no longer carries it. The
# resource holds from the first boot, before the agent runs.
#
# Nothing is pinned. system_server's PinnerService maps the home app (the agent, here) and
# WebView into its own memory and locks them there with mlock: up to 60 MiB of the home app's
# APK and 20 MiB of WebView's, each with its odex, vdex and app image on top, which only a
# global limit of a tenth of the guest's memory bounds. It is meant to keep a phone's launcher
# and WebView quick to start under memory pressure. Locked pages are neither reclaimed nor
# compressed into zram, so the idle reclaim could not hand them back and the host kept them
# for the whole session, and they counted in system_server's PSS. Unlocked, they are page
# cache like any app's code: read back from the disk in a few milliseconds when the agent or
# a WebView needs them again, and given back while Android idles. The global limit at 0 keeps
# anything else (the camera or assistant pins a device may turn on) from pinning either.
PINNER_OVERLAY_INTEGERS = {
    "config_pinnerHomePinBytes": 0,
    "config_pinnerWebviewPinBytes": 0,
    "config_pinnerMaxPinnedMemoryPercentage": 0,
}
# The navigation mode is gestural (2, as AOSP's gesture navigation overlay sets it). Apps lay
# out for a gesture navigation phone, the mode that leaves the least below their bottom bars.
# Left at three-button (0), the framework drew its contrast scrim behind any navigation bar
# inset an edge-to-edge app has (a translucent white bar under YouTube's dark Shorts player and
# under the Play Store's and FLO's bottom bars, while tasks had one), and an IME window drew a
# button bar of its own below a keyboard app. A gesture phone draws neither.
NAVIGATION_MODE_GESTURAL = 2
FRAMEWORK_OVERLAY_INTEGERS = {"config_tapTimeoutMillis": 0, "config_customizedMaxCachedProcesses": 8,
                              "config_navBarInteractionMode": NAVIGATION_MODE_GESTURAL,
                              **PINNER_OVERLAY_INTEGERS}
# The user's aspect ratio override of an app, which Settings offers on the app's aspect ratio
# page and a task window's system menu opens. The window manager applies the override only
# while this flag is on, and Android leaves it off unless a device turns it on, as large
# screen devices do.
#
# The window manager keeps the boot animation up until a wallpaper has drawn
# (config_checkWallpaperAtBoot). The image has no wallpaper to draw: Android's default one is
# SystemUI's ImageWallpaper, and SystemUI is removed, so the window manager gave up only at
# its 30 s boot timeout ("BOOT TIMEOUT: forcing display enabled"). Every boot was 30 s
# longer, and the user's storage was unlocked, and widgets became available, 30 s later.
#
# The agent is the guest's network location provider, answered by the host's location, with or
# without Google Play: with the overlay flag off, the location manager binds the package the
# string names and no other, where Google Play's provider would otherwise win on its higher
# service version. The agent is the geocode provider only without Google Play: these values
# name it, and the Google apps overlay (GAPPS_FRAMEWORK_OVERLAY) names Google's geocoder instead
# on a boot with the Google apps image.
#
# Nothing is drawn along a task's bottom edge: a task has no navigation bar inset (see
# NAVIGATION_BAR_DIMENS), and should one reach an app anyway, from a later framework, its
# band is transparent, as on a gesture navigation phone. An app that does not draw behind the navigation bar gets the background Android
# draws for it there (DecorView's navigation bar colour view), in the navigation bar colour
# its theme or code sets. With none set, Android paints it black (navigation_bar_compatible)
# unless config_navBarDefaultTransparent says the default is transparent, and over a
# transparent colour it draws a translucent scrim for contrast unless config_navBarNeedsScrim
# says the bar needs none. AOSP's gesture navigation overlay sets both the way they are here,
# so no black or grey strip can show along a window's bottom edge.
#
# The device has no adaptive brightness (ADAPTIVE_BRIGHTNESS). Cuttlefish's overlay says it
# has, for Settings' toggle. On a PC the host owns the monitor's brightness, and the guest's
# display passes no brightness to it, so adaptive brightness would read the light sensor the
# host may forward only to set a level nothing shows. Off, the display power controller makes
# no automatic brightness controller and never listens to the light sensor for it, and
# Settings counts its adaptive brightness pages unavailable, in search too (the Display
# page's row goes with its category: SETTINGS_PREFERENCES_WITHOUT_BRIGHTNESS).
ADAPTIVE_BRIGHTNESS = "config_automatic_brightness_available"
# The guest's display never turns by itself (AUTO_ROTATION off, and DISPLAY_SETTINGS). The
# host turns each task window with its desktop when the user turns a convertible, and hands
# the apps sensor readings on the axes of the screen as the user sees it. Cuttlefish's display
# turned by the accelerometer the host lends it (Cuttlefish's SettingsProvider overlay turns
# auto-rotation on), so an app on a laptop turned upside down was turned twice and showed
# upside down. Without auto-rotation the window manager neither listens to the accelerometer
# for the display nor offers the switch in Settings, whatever the user's setting says.
AUTO_ROTATION = "config_supportAutoRotation"
FRAMEWORK_OVERLAY_BOOLEANS = {
    ADAPTIVE_BRIGHTNESS: False,
    AUTO_ROTATION: False,
    "config_appCompatUserAppAspectRatioSettingsIsEnabled": True,
    "config_checkWallpaperAtBoot": False,
    "config_enableNetworkLocationOverlay": False,
    "config_enableGeocoderOverlay": False,
    "config_navBarDefaultTransparent": True,
    "config_navBarNeedsScrim": False,
}
# The device configurator: the package the framework lets write DeviceConfig, Android's server
# flags (WRITE_DEVICE_CONFIG and WRITE_ALLOWLISTED_DEVICE_CONFIG are "configurator"
# permissions). On a phone with Google Play it is Google Play services, whose platform
# configurator copies the flags Google serves into DeviceConfig. The image is built from AOSP,
# which names no configurator ("Configurator: none" in `dumpsys package`), so Play services was
# never granted those permissions and retried: one boot on a PC fired its RETRY_UPDATE alarm 720
# times in about ten minutes, each a run of the Play services process. Without Google Play
# no package has this name, and the framework takes the configurator to be absent, as before.
GAPPS_CONFIGURATOR = "com.google.android.gms"
FRAMEWORK_OVERLAY_STRINGS = {
    "config_deviceConfiguratorPackageName": GAPPS_CONFIGURATOR,
    "config_networkLocationProviderPackageName": "io.github.thisisthepy.dsa.agent",
    "config_geocoderProviderPackageName": "io.github.thisisthepy.dsa.agent",
}
# Google apps: on a boot with the Google apps image (the host puts androidboot.dsa.gapps=on
# in the bootconfig, so ro.boot.dsa.gapps is on before the package manager scans the overlays),
# this static overlay, above the framework overlay, names Google's geocoder, and the agent is
# not the geocode provider: Google's answers with street addresses and turns addresses into
# positions, which the host's boundary data does not. Without the Google apps image the package
# manager leaves the overlay out, and the agent's geocoder (the framework overlay's values)
# stands. The network location provider stays the agent's either way.
GAPPS_FRAMEWORK_OVERLAY_APK = "DsaFrameworkGappsOverlay.apk"
GAPPS_GEOCODER_PACKAGE = "com.google.android.gms"
GAPPS_FRAMEWORK_OVERLAY = {
    "bool/config_enableGeocoderOverlay": False,
    "string/config_geocoderProviderPackageName": GAPPS_GEOCODER_PACKAGE,
}
# The settings a fresh data partition starts with, which SettingsProvider takes from its own
# resources the first time it runs. Bluetooth starts off: AOSP's default is on, and the
# Bluetooth service turns on at every boot whose setting is on, which keeps the Bluetooth app
# (about 13 MiB, and more in swap) and the guest's Bluetooth HAL running while no app uses
# Bluetooth. The agent turns the adapter on while an app that uses Bluetooth is open, and off
# again after it closes, which keeps the setting off from then on.
#
# Auto-rotation starts off too. Cuttlefish's own SettingsProvider overlay turns it on (AOSP's
# default is off); AUTO_ROTATION makes the window manager ignore the setting either way, and
# this keeps the setting itself from saying the display turns.
SETTINGS_PROVIDER_OVERLAY_APK = "DsaSettingsProviderOverlay.apk"
ACCELEROMETER_ROTATION_DEFAULT = "def_accelerometer_rotation"
SETTINGS_PROVIDER_DEFAULTS = {
    "bool/def_bluetooth_on": False,
    f"bool/{ACCELEROMETER_ROTATION_DEFAULT}": False,
}
# The host window's title bar is Android's status bar (see SERVICES_INSETS_CODE): many apps
# take the status bar's height from the framework's resources (getIdentifier("status_bar_height",
# "dimen", "android"), or SystemBarUtils' status_bar_height_default) rather than from their
# window's insets, and pad their own status bar background and toolbar by it, as they would on
# a phone. These resources are the title bar's height, so such an app also stays clear of it.
#
# The host draws the title bar at the height a standard window's caption and top border have
# at the monitor's DPI (STATUS_BAR_TITLE_HEIGHTS, read from AdjustWindowRectExForDpi on the
# Windows host with the default theme), and Android draws at 131 times the monitor's scale,
# rounded and made even (status_bar_density, as the host's density_for_dpi). The title bar is
# then 34.0 to 38.2 dp high depending on the scale (35.4 dp at 200%), so each density Android draws at on a
# monitor scale gets its own value, which getDimensionPixelSize rounds to the title bar's
# pixels exactly. Android picks the nearest density for a task that draws at another one (an
# app that keeps its density on a monitor of another scale), which differs from the title bar
# by at most a few dp. The values without a density are the highest, at a scale of 100%, so
# an app never pads less than the title bar.
STATUS_BAR_TITLE_HEIGHTS = {96: 31, 120: 38, 144: 45, 168: 52, 192: 58, 216: 65, 240: 72, 264: 79,
                            288: 85, 336: 99, 384: 112, 432: 126, 480: 139}
STATUS_BAR_DIMENS = ["status_bar_height", "status_bar_height_default", "status_bar_height_portrait",
                     "status_bar_height_landscape"]


def status_bar_density(dpi):
    """The density Android draws at on a monitor of `dpi`: 131 x the scale, rounded to the
    nearest dpi and then down to an even number."""
    return ((dpi * 131 + 48) // 96) & ~1


def status_bar_heights():
    """{density: dp}: the status bar height for each density Android draws at on a monitor
    scale, the title bar's height there in dp."""
    return {status_bar_density(dpi): px * BASE_DENSITY / status_bar_density(dpi)
            for dpi, px in STATUS_BAR_TITLE_HEIGHTS.items()}


def status_bar_overlay_files():
    """The framework overlay's status bar height values: {path: XML}, one values folder per
    density and the default one."""
    heights = status_bar_heights()

    def values(dp):
        return resources_xml([f'<dimen name="{name}">{dp:.4f}dp</dimen>' for name in STATUS_BAR_DIMENS])

    files = {"res/values/dsa_status_bar.xml": values(max(heights.values()))}
    for density, dp in sorted(heights.items()):
        files[f"res/values-{density}dpi/dsa_status_bar.xml"] = values(dp)
    return files


# The host has no Android navigation bar, and the agent gives a task no navigation bar inset:
# an app's bottom bar and the end of its lists sit on the window's bottom edge, as the app
# lays them out without a navigation bar. A band below them, such as the 24 dp a gesture
# navigation phone's navigation bar insets an app by, stays empty in a window, where the
# phone shows its gesture handle. Apps that take the navigation bar's height from the
# framework's resources rather than from their insets read these, so they are 0 as well, and
# such an app keeps no band either. Android sets them to 48 dp, and to 56 dp from a smallest
# width of 900 dp, which the guest's display has: an app that read them padded its bottom by
# 56 dp while its inset was 0. The overlay gives each a value in both of those
# configurations, so neither of Android's is used. navigation_bar_frame_height (and its
# landscape value) is what Android's window manager lays a navigation bar window out at, an
# IME window's own navigation bar too, and apps read it as the bar's height as well.
# navigation_bar_gesture_height takes its value from it.
NAVIGATION_BAR_HEIGHT_DP = 0
NAVIGATION_BAR_DIMENS = ["navigation_bar_height", "navigation_bar_height_landscape",
                         "navigation_bar_frame_height", "navigation_bar_frame_height_landscape"]
# The smallest widths framework-res gives navigation_bar_height a value of its own at (0: any).
NAVIGATION_BAR_SMALLEST_WIDTHS = [0, 900]


def navigation_bar_overlay_files():
    """The framework overlay's navigation bar height values: {path: XML}, one values folder
    for each of NAVIGATION_BAR_SMALLEST_WIDTHS."""
    xml = resources_xml([f'<dimen name="{name}">{NAVIGATION_BAR_HEIGHT_DP}dp</dimen>'
                         for name in NAVIGATION_BAR_DIMENS])
    return {f"res/values{f'-sw{sw}dp' if sw else ''}/dsa_navigation_bar.xml": xml
            for sw in NAVIGATION_BAR_SMALLEST_WIDTHS}


FRAMEWORK_OVERLAY_APKCERTS = (
    'name="DsaFrameworkOverlay.apk" certificate="build/make/target/product/security/platform.x509.pem" '
    'private_key="build/make/target/product/security/platform.pk8" partition="vendor"'
)
FRAMEWORK_OVERLAY_FS_CONFIG = [
    "vendor/overlay 0 0 755 capabilities=0x0",
    "vendor/overlay/DsaFrameworkOverlay.apk 0 0 644 capabilities=0x0",
]
VENDOR_OVERLAY_CONTEXT = "/vendor/overlay(/.*)? u:object_r:vendor_overlay_file:s0"
# A static overlay of Settings, built the same way. It replaces SettingsLib's toolbar back
# icon, whose circle is drawn 8 dp right of the centre of the button that holds it. The
# framework centres the button's hover layer and ripple on the button, so both showed left of
# the circle, at every density. The replacement centres the circle in the same 56 dp.
SETTINGS_OVERLAY_APK = "VENDOR/overlay/DsaSettingsOverlay.apk"
SETTINGS_OVERLAY_PACKAGE = "io.github.thisisthepy.dsa.overlay.settings"
SETTINGS_OVERLAY_TARGET = "com.android.settings"
SETTINGS_BACK_ICON = "settingslib_expressive_icon_back"
SETTINGS_BACK_INSET_DP = 8
# Settings' lists take the space below their last row from the navigation bar inset alone
# (Utils.setupEdgeToEdge pads the content view by it), and a task has none. The room they
# keep there instead is set in Settings.apk itself (SETTINGS_LIST_END), not here: the overlay
# leaves their layouts as they are.
#
# The overlay names what it replaces in a resource map (android:resourcesMap) instead of by
# matching names. Only then does the framework rewrite the overlay layouts' references to
# their own ids and attributes into Settings' ids, which the code and the theme look up. The
# ids and the attributes map onto themselves: nothing reads their values.
SETTINGS_OVERLAY_MAP = "dsa_overlay"
SETTINGS_OVERLAID = [
    f"drawable/{SETTINGS_BACK_ICON}",
]
# Settings' own switches for what a device has. The emergency SOS gesture's settings belong
# to EmergencyInfo, which the image leaves out (UNNEEDED_APPS): a guest with no modem places
# no emergency call. Settings shows the gesture's entry on its Safety & emergency page unless
# this says the device has none, and the entry's summary asked EmergencyInfo's provider,
# which ended Settings each time the page opened (see SETTINGS_CODE_WITHOUT_REMOVED_APPS).
# Off, the entry's controller is unavailable: the page leaves the row out and asks nothing,
# and search does not list the gesture's page.
SETTINGS_OVERLAY_BOOLEANS = {
    "config_show_emergency_gesture_settings": False,
}
# SettingsLib's arrow (packages/SettingsLib/CollapsingToolbarBaseActivity, Android 16).
SETTINGS_BACK_ARROW = (
    "M3.626,9L8.526,13.9C8.726,14.1 8.817,14.333 8.801,14.6C8.801,14.867 8.701,15.1 8.501,15.3"
    "C8.301,15.483 8.067,15.583 7.801,15.6C7.534,15.6 7.301,15.5 7.101,15.3L0.501,8.7"
    "C0.401,8.6 0.326,8.492 0.276,8.375C0.242,8.258 0.226,8.133 0.226,8"
    "C0.226,7.867 0.242,7.742 0.276,7.625C0.326,7.508 0.401,7.4 0.501,7.3L7.101,0.7"
    "C7.284,0.517 7.509,0.425 7.776,0.425C8.059,0.425 8.301,0.517 8.501,0.7"
    "C8.701,0.9 8.801,1.142 8.801,1.425C8.801,1.692 8.701,1.925 8.501,2.125L3.626,7H14.801"
    "C15.084,7 15.317,7.1 15.501,7.3C15.701,7.483 15.801,7.717 15.801,8"
    "C15.801,8.283 15.701,8.525 15.501,8.725C15.317,8.908 15.084,9 14.801,9H3.626Z"
)
SETTINGS_OVERLAY_APKCERTS = (
    'name="DsaSettingsOverlay.apk" certificate="build/make/target/product/security/platform.x509.pem" '
    'private_key="build/make/target/product/security/platform.pk8" partition="vendor"'
)
SETTINGS_OVERLAY_FS_CONFIG = [
    "vendor/overlay 0 0 755 capabilities=0x0",
    "vendor/overlay/DsaSettingsOverlay.apk 0 0 644 capabilities=0x0",
]

# The design of the screens Android draws itself: Settings, Files (DocumentsUI), the
# permission screens and dialogs (PermissionController), the install dialogs
# (PackageInstaller), the share sheet (IntentResolver), and the framework's dialogs and toasts.
# A large title at the top of a screen folds into the toolbar as the list scrolls, and starts
# folded in a window under 600 dp tall, where it would take a third of the height. Lists are
# grouped in rounded cards with the page showing between the groups, titles are bold, the
# accent is blue, both themes follow the same rules, and dialogs have rounded corners with
# their buttons side by side along the bottom.
#
# Static overlays carry it, one per app, each built with aapt2 against the image's own
# framework-res and checked against the app it overlays: every resource it replaces must be
# there, and the overlay records the resource tables it was built against
# (SYSTEM_OVERLAY_RECORD), which check-image.py compares with the image's. Overlays reference
# the framework's resources and the resources they replace; their own, such as the search
# icon, resolve in the overlay itself. The fonts are the image's own Roboto, at its bold
# weight, and every drawing is DSA's own.
DESIGN_CORNER_DP = 26
DESIGN_TALL_WINDOW_DP = 600
DESIGN_TITLE_AREA_DP = 200
DESIGN_LARGE_TITLE_DP = 36
DESIGN_TOOLBAR_TITLE_DP = 20
DESIGN_FONT = "sans-serif"
SYSTEM_OVERLAY_RECORD = "assets/dsa-overlay.json"
SYSTEM_OVERLAY_MAP = "dsa_overlay"
FRAMEWORK_RES = "SYSTEM/framework/framework-res.apk"
# Each overlay: its file in /vendor/overlay, its package, the package it overlays, where that
# package's APK is in target_files (a path suffix, or the permission APEX), and what is wrong
# with an image that lacks it. An overlay of a package that declares overlayable sets names
# the set its resources are in ("overlayable"), or it never applies (overlay_manifest).
SYSTEM_OVERLAYS = [
    {"apk": "DsaFrameworkOverlay.apk", "package": FRAMEWORK_OVERLAY_PACKAGE, "target": "android",
     "target_apk": FRAMEWORK_RES,
     "without": "a press on a list row shows only after the 100 ms tap timeout, the framework's "
                "dialogs, toasts and colours keep Android's own look, apps that pad by the status or "
                "navigation bar heights do not line up with the window, and a band shows along the "
                "bottom of apps that pad by the navigation bar's height"},
    {"apk": "DsaSettingsOverlay.apk", "package": SETTINGS_OVERLAY_PACKAGE, "target": SETTINGS_OVERLAY_TARGET,
     "target_apk": "/priv-app/Settings/Settings.apk",
     "without": "Settings' back button shows its hover and ripple 8 dp left of its circle, and Settings "
                "has no large title or rounded cards"},
    {"apk": "DsaDocumentsUiOverlay.apk", "package": "io.github.thisisthepy.dsa.overlay.documentsui",
     "target": "com.android.documentsui", "target_apk": "/priv-app/DocumentsUI/DocumentsUI.apk",
     "overlayable": "DocumentsUICustomization",
     "without": "Files keeps its old look instead of the rounded one"},
    {"apk": "DsaPermissionControllerOverlay.apk", "package": "io.github.thisisthepy.dsa.overlay.permissioncontroller",
     "target": "com.android.permissioncontroller", "target_apk": None,
     "overlayable": "PermissionControllerStyles",
     "without": "the permission dialog's title is not bold"},
    {"apk": "DsaPackageInstallerOverlay.apk", "package": "io.github.thisisthepy.dsa.overlay.packageinstaller",
     "target": "com.android.packageinstaller", "target_apk": "/priv-app/PackageInstaller/PackageInstaller.apk",
     "without": "the install dialog's title is not bold"},
    {"apk": "DsaIntentResolverOverlay.apk", "package": "io.github.thisisthepy.dsa.overlay.intentresolver",
     "target": "com.android.intentresolver", "target_apk": "/priv-app/IntentResolver/IntentResolver.apk",
     "overlayable": "IntentResolver",
     "without": "the share sheet's headline keeps its small size"},
    {"apk": "DsaFrameworkGappsOverlay.apk", "package": "io.github.thisisthepy.dsa.overlay.framework.gapps",
     "target": "android", "target_apk": FRAMEWORK_RES,
     # Above the framework overlay, whose geocoder values it replaces.
     "priority": 101, "required_property": ("ro.boot.dsa.gapps", "on"),
     "without": "with Google Play installed, apps' address lookups still go to DSA's geocoder instead of "
                "Google's"},
    # SettingsProvider declares no overlayable sets. Cuttlefish's own overlay of it has priority 1
    # and leaves def_bluetooth_on as it is; this one is above it.
    {"apk": SETTINGS_PROVIDER_OVERLAY_APK, "package": "io.github.thisisthepy.dsa.overlay.settingsprovider",
     "target": "com.android.providers.settings", "target_apk": "/priv-app/SettingsProvider/SettingsProvider.apk",
     "without": "a fresh Android turns Bluetooth on at every boot, and the Bluetooth app and HAL run while no "
                "app uses Bluetooth, and its display starts with auto-rotation on"},
]
SYSTEM_OVERLAY_FILES = [overlay["apk"] for overlay in SYSTEM_OVERLAYS]
# The overlays built from a resource map (design_overlay_resources): the design's, and the
# Google apps overlay. The framework and Settings overlays are built by their own functions,
# which other changes made first.
DESIGN_OVERLAYS = SYSTEM_OVERLAY_FILES[2:]

# The blue accent: one tonal ramp (tone 0 is white, 1000 black) for the framework's first
# accent palette, which older apps and the DeviceDefault theme read, and the colour roles
# Material 3 apps read, in both themes. With no theme service in the guest (no SystemUI),
# the framework's own values are the colours every app gets.
DESIGN_BLUE_TONES = {
    0: "#FFFFFF", 10: "#FAFBFF", 50: "#EDF2FF", 100: "#D8E3FF", 200: "#ADC6FF", 300: "#7FA8FF",
    400: "#4F8AFF", 500: "#2B6EF2", 600: "#1A5AD7", 700: "#0D46AE", 800: "#053486", 900: "#001B4A",
    1000: "#000000",
}


# Every other colour role comes from the same blue, the way Material's tonal spot scheme makes
# them: the secondary palette is the blue with little colour, the tertiary the blue's hue turned
# 60 degrees towards cyan (towards violet it reads as a dull purple beside the blue), the
# neutrals the blue nearly grey. A palette's tone is its CIE L* (0 black, 100 white), so two
# roles a fixed number of tones apart have the same contrast whatever their hue; hue and chroma
# are OKLCh's, which keeps a hue as it gets lighter (blue stays blue, not violet). Without
# this, every role the design does not set keeps the framework's own grey violet scheme, and
# the apps mix the blue primary with lavender containers, a violet tertiary and dark theme
# surfaces of another hue. The agent makes the same palettes from the host's accent at run time.
DESIGN_SEED = "#2B6EF2"
# Each palette: its hue offset from the seed's (degrees) and its chroma (OKLCh). The first
# accent keeps at least this chroma, more when the seed has more.
DESIGN_PALETTES = {
    "accent1": (0, 0.09), "accent2": (0, 0.04), "accent3": (-60, 0.06),
    "neutral1": (0, 0.008), "neutral2": (0, 0.018),
}
# Each shade of a framework palette (system_accent1_500 and so on) and the tone it has.
DESIGN_SHADE_TONES = {0: 100, 10: 99, 50: 95, 100: 90, 200: 80, 300: 70, 400: 60, 500: 50,
                      600: 40, 700: 30, 800: 20, 900: 10, 1000: 0}
# Each colour role of each theme: the palette and the tone it takes.
DESIGN_ROLE_TONES = {
    "light": {
        "primary": ("accent1", 40), "on_primary": ("accent1", 100),
        "primary_container": ("accent1", 90), "on_primary_container": ("accent1", 10),
        "inverse_primary": ("accent1", 80), "surface_tint": ("accent1", 40),
        "primary_dim": ("accent1", 35), "control_activated": ("accent1", 90),
        "secondary": ("accent2", 40), "on_secondary": ("accent2", 100),
        "secondary_container": ("accent2", 90), "on_secondary_container": ("accent2", 10),
        "secondary_dim": ("accent2", 35),
        "tertiary": ("accent3", 40), "on_tertiary": ("accent3", 100),
        "tertiary_container": ("accent3", 90), "on_tertiary_container": ("accent3", 10),
        "tertiary_dim": ("accent3", 35),
        "on_background": ("neutral1", 10), "on_surface": ("neutral1", 10),
        "surface_variant": ("neutral2", 90), "on_surface_variant": ("neutral2", 30),
        "control_normal": ("neutral2", 30),
        "outline": ("neutral2", 50), "outline_variant": ("neutral2", 80),
        "inverse_surface": ("neutral1", 20), "inverse_on_surface": ("neutral1", 95),
        "palette_key_color_primary": ("accent1", 50), "palette_key_color_secondary": ("accent2", 50),
        "palette_key_color_tertiary": ("accent3", 50), "palette_key_color_neutral": ("neutral1", 50),
        "palette_key_color_neutral_variant": ("neutral2", 50),
    },
    "dark": {
        "primary": ("accent1", 80), "on_primary": ("accent1", 20),
        "primary_container": ("accent1", 30), "on_primary_container": ("accent1", 90),
        "inverse_primary": ("accent1", 40), "surface_tint": ("accent1", 80),
        "primary_dim": ("accent1", 75), "control_activated": ("accent1", 30),
        "secondary": ("accent2", 80), "on_secondary": ("accent2", 20),
        "secondary_container": ("accent2", 30), "on_secondary_container": ("accent2", 90),
        "secondary_dim": ("accent2", 75),
        "tertiary": ("accent3", 80), "on_tertiary": ("accent3", 20),
        "tertiary_container": ("accent3", 30), "on_tertiary_container": ("accent3", 90),
        "tertiary_dim": ("accent3", 75),
        "on_background": ("neutral1", 90), "on_surface": ("neutral1", 90),
        "surface_variant": ("neutral2", 30), "on_surface_variant": ("neutral2", 80),
        "control_normal": ("neutral2", 80),
        "outline": ("neutral2", 60), "outline_variant": ("neutral2", 30),
        "inverse_surface": ("neutral1", 90), "inverse_on_surface": ("neutral1", 20),
        "palette_key_color_primary": ("accent1", 50), "palette_key_color_secondary": ("accent2", 50),
        "palette_key_color_tertiary": ("accent3", 50), "palette_key_color_neutral": ("neutral1", 50),
        "palette_key_color_neutral_variant": ("neutral2", 50),
    },
}
# The fixed roles, the same in both themes.
DESIGN_FIXED_ROLE_TONES = {
    **{f"{role}_fixed": (palette, 90) for role, palette in
       (("primary", "accent1"), ("secondary", "accent2"), ("tertiary", "accent3"))},
    **{f"{role}_fixed_dim": (palette, 80) for role, palette in
       (("primary", "accent1"), ("secondary", "accent2"), ("tertiary", "accent3"))},
    **{f"on_{role}_fixed": (palette, 10) for role, palette in
       (("primary", "accent1"), ("secondary", "accent2"), ("tertiary", "accent3"))},
    **{f"on_{role}_fixed_variant": (palette, 30) for role, palette in
       (("primary", "accent1"), ("secondary", "accent2"), ("tertiary", "accent3"))},
}
def _linear(channel):
    c = channel / 255
    return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4


def _gamma(value):
    v = 12.92 * value if value <= 0.0031308 else 1.055 * value ** (1 / 2.4) - 0.055
    return round(min(max(v, 0.0), 1.0) * 255)


def color_lch(color):
    """The OKLCh lightness (0 to 100), chroma and hue (degrees) of a #RRGGBB colour."""
    value = color.lstrip("#")
    r, g, b = (_linear(int(value[i:i + 2], 16)) for i in (0, 2, 4))
    l_, m_, s_ = (math.copysign(abs(v) ** (1 / 3), v) for v in (
        0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b,
        0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b,
        0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b))
    lightness = 0.2104542553 * l_ + 0.7936177850 * m_ - 0.0040720468 * s_
    a = 1.9779984951 * l_ - 2.4285922050 * m_ + 0.4505937099 * s_
    b_ = 0.0259040371 * l_ + 0.7827717662 * m_ - 0.8086757660 * s_
    return lightness * 100, math.hypot(a, b_), math.degrees(math.atan2(b_, a)) % 360


def _lch_linear_rgb(lightness, chroma, hue):
    a, b = chroma * math.cos(math.radians(hue)), chroma * math.sin(math.radians(hue))
    lightness /= 100
    l_ = (lightness + 0.3963377774 * a + 0.2158037573 * b) ** 3
    m_ = (lightness - 0.1055613458 * a - 0.0638541728 * b) ** 3
    s_ = (lightness - 0.0894841775 * a - 1.2914855480 * b) ** 3
    return (4.0767416621 * l_ - 3.3077115913 * m_ + 0.2309699292 * s_,
            -1.2684380046 * l_ + 2.6097574011 * m_ - 0.3413193965 * s_,
            -0.0041960863 * l_ - 0.7034186147 * m_ + 1.7076147010 * s_)


def tone_color(hue, chroma, tone):
    """The #RRGGBB colour of a tone (CIE L*, 0 to 100) at an OKLCh hue, with the given chroma
    or, where the screen cannot show that much, the most it can."""
    if tone >= 100:
        return "#FFFFFF"
    if tone <= 0:
        return "#000000"
    # The OKLab lightness of a grey with that L*: the cube root of its luminance.
    f = (tone + 16) / 116
    luminance = f ** 3 if f ** 3 > 216 / 24389 else (116 * f - 16) / (24389 / 27)
    lightness = 100 * luminance ** (1 / 3)

    def inside(c):
        return all(-1e-4 <= v <= 1 + 1e-4 for v in _lch_linear_rgb(lightness, c, hue))

    low, high = 0.0, float(chroma)
    if not inside(high):
        for _ in range(24):
            middle = (low + high) / 2
            low, high = (middle, high) if inside(middle) else (low, middle)
        high = low
    return "#" + "".join(f"{_gamma(v):02X}" for v in _lch_linear_rgb(lightness, high, hue))


def dynamic_palettes(seed):
    """The five framework palettes of a seed colour: {palette: (hue, chroma)}."""
    _, chroma, hue = color_lch(seed)
    palettes = {}
    for name, (turn, amount) in DESIGN_PALETTES.items():
        palettes[name] = ((hue + turn) % 360, max(chroma, amount) if name == "accent1" else amount)
    return palettes


def dynamic_scheme(seed):
    """The framework colours of a seed colour: each palette's shades in both themes, and each
    colour role."""
    palettes = dynamic_palettes(seed)
    colors = {}
    for name, (hue, chroma) in palettes.items():
        for shade, tone in DESIGN_SHADE_TONES.items():
            value = tone_color(hue, chroma, tone)
            for theme in ("light", "dark"):
                colors[f"system_{name}_{shade}_{theme}"] = value
    for theme, roles in DESIGN_ROLE_TONES.items():
        for role, (palette, tone) in roles.items():
            colors[f"system_{role}_{theme}"] = tone_color(*palettes[palette], tone)
    for role, (palette, tone) in DESIGN_FIXED_ROLE_TONES.items():
        colors[f"system_{role}"] = tone_color(*palettes[palette], tone)
    return colors


# The page is a light grey (or black) and the cards on it white (or a dark grey), so the
# cards stand out; dialogs and sheets sit a step above the page. The values set here by hand
# replace the scheme's.
DESIGN_COLORS = {
    **dynamic_scheme(DESIGN_SEED),
    **{f"system_accent1_{tone}_{theme}": value for tone, value in DESIGN_BLUE_TONES.items()
       for theme in ("light", "dark")},
    "system_primary_light": "#0B64D8",
    "system_on_primary_light": "#FFFFFF",
    "system_primary_container_light": "#D8E3FF",
    "system_on_primary_container_light": "#001B4A",
    "system_inverse_primary_light": "#ADC6FF",
    "system_surface_tint_light": "#0B64D8",
    "system_palette_key_color_primary_light": "#2B6EF2",
    "system_primary_dim_light": "#0D56BD",
    "system_primary_dark": "#6FA3FF",
    "system_on_primary_dark": "#002E6E",
    "system_primary_container_dark": "#0D46AE",
    "system_on_primary_container_dark": "#D8E3FF",
    "system_inverse_primary_dark": "#0B64D8",
    "system_surface_tint_dark": "#6FA3FF",
    "system_palette_key_color_primary_dark": "#2B6EF2",
    "system_primary_dim_dark": "#5B94F5",
    "system_primary_fixed": "#D8E3FF",
    "system_primary_fixed_dim": "#ADC6FF",
    "system_on_primary_fixed": "#001B4A",
    "system_on_primary_fixed_variant": "#0D46AE",
    "system_background_light": "#F2F2F5",
    "system_surface_light": "#F2F2F5",
    "system_surface_dim_light": "#DADADF",
    "system_surface_bright_light": "#FFFFFF",
    "system_surface_container_lowest_light": "#FFFFFF",
    "system_surface_container_low_light": "#F7F7FA",
    "system_surface_container_light": "#F2F2F5",
    "system_surface_container_high_light": "#FAFAFC",
    "system_surface_container_highest_light": "#E6E6EB",
    "system_background_dark": "#000000",
    "system_surface_dark": "#000000",
    "system_surface_dim_dark": "#000000",
    "system_surface_bright_dark": "#1C1C1F",
    "system_surface_container_lowest_dark": "#000000",
    "system_surface_container_low_dark": "#0B0B0D",
    "system_surface_container_dark": "#000000",
    "system_surface_container_high_dark": "#242428",
    "system_surface_container_highest_dark": "#2C2C31",
}
# Rounded dialogs and sheets, with the cards' radius.
DESIGN_FRAMEWORK_DIMENS = {
    "config_dialogCornerRadius": f"{DESIGN_CORNER_DP}dp",
    "config_bottomDialogCornerRadius": f"{DESIGN_CORNER_DP}dp",
}
# Bold titles: dialog titles, window titles (the share sheet's among them) and toolbar
# titles of the apps that use the DeviceDefault theme. Each keeps its own parent.
DESIGN_FRAMEWORK_TITLES = {
    "TextAppearance.DeviceDefault.DialogWindowTitle": "TextAppearance.Material.DialogWindowTitle",
    "TextAppearance.DeviceDefault.WindowTitle": "TextAppearance.Material.WindowTitle",
    "TextAppearance.DeviceDefault.Widget.ActionBar.Title": "TextAppearance.Material.Widget.ActionBar.Title",
}
# A dialog's buttons, side by side across its bottom, each as wide as the others' share; a
# dialog whose buttons cannot fit still stacks them, as ButtonBarLayout does.
DIALOG_BUTTON_BAR_LAYOUT = "alert_dialog_button_bar_material"
# A toast of an app that draws its own (one that targets Android 10 or earlier): a pill on
# the theme's background, the colour the framework's own toast frame has in every DeviceDefault
# theme, rather than a square.
TOAST_LAYOUT = "transient_notification"
TOAST_FRAME = "toast_frame"
FRAMEWORK_DESIGN_OVERLAID = (
    [f"color/{name}" for name in DESIGN_COLORS]
    + [f"dimen/{name}" for name in DESIGN_FRAMEWORK_DIMENS]
    + [f"style/{name}" for name in DESIGN_FRAMEWORK_TITLES]
    + [f"layout/{DIALOG_BUTTON_BAR_LAYOUT}", f"layout/{TOAST_LAYOUT}", f"drawable/{TOAST_FRAME}"]
)

# What SettingsLib, as dsa/apps patches it, owns in Settings and PermissionController: the cards
# of a preference group (their shape, the shape a pressed row morphs to, their surface colour in
# light and dark, their corner radius), the room between groups, and the large and folded
# titles. The patched source is the one place that says them, so neither the Settings overlay
# nor an edit of a compiled APK replaces any of them: an override would put the published
# values back over the design (system_screen_override_problems checks it).
SOURCE_OWNED_SETTINGSLIB = [
    "drawable/settingslib_round_background",
    "drawable/settingslib_round_background_top",
    "drawable/settingslib_round_background_center",
    "drawable/settingslib_round_background_bottom",
    "dimen/settingslib_preference_corner_radius",
    "color/settingslib_dsa_card",
    "dimen/settingslib_dsa_inner_corner",
    "dimen/settingslib_dsa_group_gap",
    "style/ExpressivePreferenceCategoryRootLayoutStyle",
    "style/ExpressivePreferenceCategoryTitleStyle",
    "style/SettingsLibCollapsingToolbarTitle.Expanded",
    "style/SettingsLibCollapsingToolbarTitle.Collapsed",
]
# The large title of a SettingsLib page opens expanded in a window 600 dp tall or more and
# folded below it. SettingsLib's app bar takes the theme overlay SETTINGS_TITLE_THEME (an
# empty style over Material's theme); the overlay's version of it says whether the app bar
# opens expanded, in two configurations, and the app bar's layout reads that from the theme
# (SETTINGS_TITLE_EXPANDED). The style keeps Material's theme as its parent: the overlay names
# that style through a stand-in kept only for watches, which never matches, so the reference
# resolves to Settings' own style.
SETTINGS_TITLE_THEME = "SettingsLibTheme.CollapsingToolbar.Expressive"
SETTINGS_TITLE_THEME_PARENT = "Theme.MaterialComponents.DayNight"
SETTINGS_TITLE_EXPANDS = {"values-v36": False, f"values-h{DESIGN_TALL_WINDOW_DP}dp-v36": True}
# Settings' home page has no title: its app bar holds only the search bar. The overlay's
# layout puts the large title above the search bar in windows 600 dp tall or more, where it
# scrolls away and leaves the search bar as the toolbar. The ids are Settings' own, which the
# home page's code finds its views by; the search bar is drawn here, so the layout includes
# nothing of Settings'.
SETTINGS_HOME_LAYOUT = "settings_homepage_container"
SETTINGS_HOME_IDS = [
    "settings_homepage_container", "main_content_scrollable_container", "homepage_container",
    "suggestion_content", "contextual_cards_content", "main_content", "app_bar", "app_bar_container",
    "search_action_bar", "search_bar_title",
]
# Material's attributes the home layout uses, as Settings defines them.
SETTINGS_HOME_ATTRS = {
    "layout_behavior": '<attr name="layout_behavior" format="string" />',
    "layout_scrollFlags": (
        '<attr name="layout_scrollFlags">'
        '<flag name="noScroll" value="0x0" /><flag name="scroll" value="0x1" />'
        '<flag name="exitUntilCollapsed" value="0x2" /><flag name="enterAlways" value="0x4" />'
        '<flag name="enterAlwaysCollapsed" value="0x8" /><flag name="snap" value="0x10" />'
        '<flag name="snapMargins" value="0x20" /></attr>'),
}
SETTINGS_SEARCH_ICON = "dsa_search"

# Files: DocumentsUI's Material 3 look (rounded containers and the colour roles), which the
# app offers to devices through an overlayable switch and otherwise keeps for a developer
# option. Its layouts are not overlayable, so it gets no large title.
DOCUMENTSUI_DESIGN = {"bool/force_material3": "true"}
# PermissionController lets an overlay replace only what it declares overlayable: the
# permission dialog's title is, its list backgrounds are not (the patched SettingsLib draws
# them, SOURCE_OWNED_SETTINGSLIB).
PERMISSION_TITLE_STYLE = "PermissionGrantTitleMessageExpressive"
# PackageInstaller's dialog titles, for its DeviceDefault and Material 3 themes.
PACKAGE_INSTALLER_TITLES = {
    "TextAppearance.PackageInstaller.Title": ("DsaInstallerTitle", None),
    "TextAppearance.PackageInstaller.Material.Title": ("DsaInstallerMaterialTitle", 24),
}
# The share sheet's headline; its title is the framework's window title (bold above) and its
# sheet's corners the framework's bottom sheet radius.
INTENT_RESOLVER_DESIGN = {"dimen/chooser_headline_text_size": "20sp"}

# SettingsLib opens every page's large title folded: the app bar of its collapsing toolbar
# says app:expanded="false" in the layout itself, in every window. An overlay cannot change
# that attribute: it belongs to the layout, not to a style or value an overlay could replace,
# and the layout includes other SettingsLib layouts, which an overlay can name only by
# replacing them too. The compiled layouts in Settings.apk take the value from the app bar's
# theme instead (?attr/expanded), which the Settings overlay sets by the window's height
# (SETTINGS_TITLE_EXPANDS).
APP_BAR_LAYOUT = "com.google.android.material.appbar.AppBarLayout"
SETTINGS_TITLE_EXPANDED = {
    "res/layout-v36/settingslib_expressive_collapsing_toolbar_content_layout.xml": [(APP_BAR_LAYOUT, "expanded")],
    "res/layout-v36/settingslib_expressive_support_toolbar_layout.xml": [(APP_BAR_LAYOUT, "expanded")],
}
# The room below the last row of Settings' pages that are laid out in XML
# (SETTINGS_LIST_END_DP), set in the compiled layouts of Settings.apk as the padding of the
# view that scrolls, which does not clip to it:
# - preference_recyclerview is the list of every preference page (androidx.preference
#   inflates it for each PreferenceFragmentCompat, and Settings' fragments that make their own
#   list call that first). It says paddingBottom 0dp and clipToPadding false itself.
# - manage_applications_apps is the list of the app lists that are not Compose pages yet.
# - running_processes_view (Developer options' Running services) and
#   trusted_credential_list_container (Trusted credentials) are ListViews, which clip to their
#   padding unless told otherwise.
# - running_service_details (a running service's page) is a scroll view that already does
#   not clip to its padding.
# An overlay could replace only the first without copying a whole layout and naming each of
# its ids. A page with buttons fixed below what it scrolls (the setup layouts, the device
# admin page) is none of these: its buttons keep their own margins and stay where they are.
RECYCLER_VIEW = "androidx.recyclerview.widget.RecyclerView"
_LIST_END = (ANDROID_PADDING_BOTTOM, SETTINGS_LIST_END_DP)
_LIST_VIEW_END = [("ListView", *_LIST_END), ("ListView", ANDROID_CLIP_TO_PADDING, False)]
SETTINGS_LIST_END = {
    "res/layout/preference_recyclerview.xml": [(RECYCLER_VIEW, *_LIST_END)],
    "res/layout/manage_applications_apps.xml": [(RECYCLER_VIEW, *_LIST_END)],
    "res/layout/running_processes_view.xml": _LIST_VIEW_END,
    "res/layout/trusted_credential_list_container.xml": _LIST_VIEW_END,
    "res/layout/running_service_details.xml": [("androidx.core.widget.NestedScrollView", *_LIST_END)],
}
# The permission pages Settings opens (the permission manager, an app's permissions) are
# PermissionController's, with the same preference list and the same missing inset. Its
# <overlayable> lets no overlay replace the layout, so the compiled one in its APK gets the
# room (its cards are the patched SettingsLib's, see SOURCE_OWNED_SETTINGSLIB).
PERMISSION_CONTROLLER_LIST_END = {
    "res/layout/preference_recyclerview.xml": [(RECYCLER_VIEW, *_LIST_END)],
}
# What must be in Settings.apk for the room to be there: the layouts above, and the Compose
# code SETTINGS_CODE_LIST_END edits. A build without one of them lays its pages out some
# other way, which check-image.py must not take for a page that has the room.
SETTINGS_LIST_END_CLASSES = [
    f"{_SPA}/framework/compose/VerticalPaddingValues;->calculateBottomPadding-D9Ej5fM",
    f"{_SPA}/widget/scaffold/SearchScaffoldKt;->SearchScaffold",
]

SYSTEM_EXT_FS_CONFIG = "META/system_ext_filesystem_config.txt"
AGENT_FS_CONFIG = [
    "system_ext/priv-app/DsaAgent 0 0 755 capabilities=0x0",
    "system_ext/priv-app/DsaAgent/DsaAgent.apk 0 0 644 capabilities=0x0",
    "system_ext/etc/permissions/privapp-permissions-dsa-agent.xml 0 0 644 capabilities=0x0",
    "system_ext/etc/default-permissions 0 0 755 capabilities=0x0",
    "system_ext/etc/default-permissions/default-permissions-dsa-agent.xml 0 0 644 capabilities=0x0",
    "system_ext/etc/sysconfig 0 0 755 capabilities=0x0",
    "system_ext/etc/sysconfig/sysconfig-dsa-agent.xml 0 0 644 capabilities=0x0",
]


def update_vendor_file_contexts(fc_text, channeld=False, hwcomposer=False, power=False, codec2=False,
                                audio=False, gnss=False, sensors=False,
                                camera=False, keymint=False, dxg=None, bluetooth=False):
    """Adds same_process_hal_file contexts for guest graphics libraries if not present, and
    opens the DRM cards to every graphics client. With `dxg`, the dxg drivers' target_files
    names, it labels them and /dev/dxg too.

    Cuttlefish keeps its cards (graphics_device) to the composer and has clients map
    buffers through virtio-gpu's render node. Under Hyper-V, minigbm's mapper, which runs
    in every process that maps a graphics buffer, opens the vkms card instead, so the cards
    get the label clients may open. The lines are rewritten in place: a second
    specification for the same path would conflict.
    """
    lines = [
        line.replace("u:object_r:graphics_device:s0", "u:object_r:gpu_device:s0")
        if line.startswith("/dev/dri/card") else line
        for line in fc_text.splitlines()
    ]
    entries = [
        (r"/vendor/lib64/hw/vulkan\.ranchu\.so", "/vendor/lib64/hw/vulkan\\.ranchu\\.so u:object_r:same_process_hal_file:s0"),
        (r"/vendor/lib64/libOpenglSystemCommon\.so", "/vendor/lib64/libOpenglSystemCommon\\.so u:object_r:same_process_hal_file:s0"),
    ]
    if channeld:
        entries.append((r"/vendor/bin/dsa-channeld", CHANNELD_CONTEXT))
        entries.append(("/dev/block/by-name/userdata", USERDATA_DEVICE_CONTEXT))
        # The elevation helper's sockets: init gives a socket file the label its path has here.
        entries += SU_SOCKET_CONTEXTS
        # KeyMint's root key, readable only by KeyMint.
        entries.append((f"{KEYMINT_KEY_DIR}(", KEYMINT_KEY_CONTEXT))
        # The host's root certificates, which the daemon writes and every domain reads.
        entries.append((f"{CACERTS_DIR}(", CACERTS_CONTEXT))
    if hwcomposer:
        entries.append((r"/vendor/bin/hw/dsa-hwcomposer", HWCOMPOSER_CONTEXT))
    if power:
        entries += POWER_CONTEXTS
    if codec2:
        entries.append((r"/vendor/bin/hw/dsa-codec2", CODEC2_CONTEXT))
    if audio:
        entries.append((r"/vendor/bin/hw/dsa-audio", AUDIO_CONTEXT))
    if gnss:
        entries.append((r"/vendor/bin/hw/dsa-gnss", GNSS_CONTEXT))
    if bluetooth:
        entries.append((r"/vendor/bin/hw/dsa-bluetooth", BLUETOOTH_CONTEXT))
        entries.append((f"{BLUETOOTH_DATA_DIR}(", BLUETOOTH_DATA_CONTEXT))
    if keymint:
        entries.append((r"/vendor/bin/hw/dsa-keymint", KEYMINT_CONTEXT))
    if sensors:
        entries.append((r"/vendor/bin/hw/dsa-sensors", SENSORS_CONTEXT))
    if camera:
        entries.append((r"/vendor/bin/hw/dsa-camera", CAMERA_CONTEXT))
    # The kernel's shared picture memory: the codec HAL alone may open it.
    entries.append((r"/dev/dsa_video_pictures", VIDEO_PICTURES_DEVICE_CONTEXT))
    # The kernel's shared graphics memory: every GPU user may open it.
    entries.append((r"/dev/dsa_graphics_memory", GRAPHICS_MEMORY_DEVICE_CONTEXT))
    # The kernel's shared print documents: the agent alone may open it.
    entries.append((r"/dev/dsa_print_documents", PRINT_DOCUMENTS_DEVICE_CONTEXT))
    if dxg:
        entries += dxg_vendor_file_contexts(dxg)
    # Usually there already, as /(vendor|system/vendor)/overlay(/.*)?.
    entries.append(("overlay(/.*)?", VENDOR_OVERLAY_CONTEXT))
    for pattern, rule in entries:
        if not any(pattern in line for line in lines):
            lines.append(rule)
    return "\n".join(lines) + ("\n" if lines else "")


def update_vendor_service_contexts(text, codec2=False, channeld=True, camera=False):
    """Labels the daemon's binder service in vendor_service_contexts if it is not yet, the
    codec HAL's when `codec2` is set, and the camera HAL's when `camera` is set."""
    lines = text.splitlines()
    if channeld and not any(line.split()[:1] == [CHANNEL_INSTANCE] for line in lines):
        lines.append(CHANNEL_SERVICE_CONTEXT)
    if codec2 and not any(line.split()[:1] == [CODEC2_INSTANCE] for line in lines):
        lines.append(CODEC2_SERVICE_CONTEXT)
    if camera and not any(line.split()[:1] == [CAMERA_INSTANCE] for line in lines):
        lines.append(CAMERA_SERVICE_CONTEXT)
    return "\n".join(lines) + "\n"


def update_vendor_property_contexts(text):
    """Gives the daemon's properties their types in vendor_property_contexts if they have none."""
    lines = text.splitlines()
    if not any(line.split()[:1] == [RECLAIM_PROPERTY] for line in lines):
        lines.append(RECLAIM_PROPERTY_CONTEXT)
    if not any(line.split()[:1] == [RECLAIM_STEP_PROPERTY] for line in lines):
        lines.append(RECLAIM_STEP_PROPERTY_CONTEXT)
    if not any(line.split()[:1] == [TRIM_PROPERTY] for line in lines):
        lines.append(TRIM_PROPERTY_CONTEXT)
    if not any(line.split()[:1] == [TRIM_SIZE_PROPERTY] for line in lines):
        lines.append(TRIM_SIZE_PROPERTY_CONTEXT)
    if not any(line.split()[:1] == [TRIM_SWAPPINESS_PROPERTY] for line in lines):
        lines.append(TRIM_SWAPPINESS_PROPERTY_CONTEXT)
    if not any(line.split()[:1] == [MEMORY_REPORT_PROPERTY] for line in lines):
        lines.append(MEMORY_REPORT_PROPERTY_CONTEXT)
    for name, context in WRITEBACK_PROPERTY_CONTEXTS.items():
        if not any(line.split()[:1] == [name] for line in lines):
            lines.append(context)
    if not any(line.split()[:1] == [BOOT_PROPERTY] for line in lines):
        lines.append(BOOT_PROPERTY_CONTEXT)
    if not any(line.split()[:1] == [ADB_PROPERTY] for line in lines):
        lines.append(ADB_PROPERTY_CONTEXT)
    if not any(line.split()[:1] == [SHARES_PROPERTY] for line in lines):
        lines.append(SHARES_PROPERTY_CONTEXT)
    if not any(line.split()[:1] == [FILES_PROPERTY] for line in lines):
        lines.append(FILES_PROPERTY_CONTEXT)
    if not any(line.split()[:1] == [ROOT_ELEVATION_PROPERTY] for line in lines):
        lines.append(ROOT_ELEVATION_PROPERTY_CONTEXT)
    if not any(line.split()[:1] == [DNS_PROPERTY] for line in lines):
        lines.append(DNS_PROPERTY_CONTEXT)
    if not any(line.split()[:1] == [DEVICE_PORTS_PROPERTY] for line in lines):
        lines.append(DEVICE_PORTS_PROPERTY_CONTEXT)
    if not any(line.split()[:1] == [GOOGLE_DEVICE_ID_PROPERTY] for line in lines):
        lines.append(GOOGLE_DEVICE_ID_PROPERTY_CONTEXT)
    if not any(line.split()[:1] == [HOST_MEMORY_PROPERTY] for line in lines):
        lines.append(HOST_MEMORY_PROPERTY_CONTEXT)
    if not any(line.split()[:1] == [HOST_MEMORY_REAL_PROPERTY] for line in lines):
        lines.append(HOST_MEMORY_REAL_PROPERTY_CONTEXT)
    if not any(line.split()[:1] == [VIDEO_PICTURES_PROPERTY] for line in lines):
        lines.append(VIDEO_PICTURES_PROPERTY_CONTEXT)
    if not any(line.split()[:1] == [GRAPHICS_MEMORY_PROPERTY] for line in lines):
        lines.append(GRAPHICS_MEMORY_PROPERTY_CONTEXT)
    if not any(line.split()[:1] == [PRINT_DOCUMENTS_PROPERTY] for line in lines):
        lines.append(PRINT_DOCUMENTS_PROPERTY_CONTEXT)
    for name, context in {**GAPPS_COMPILE_PROPERTY_CONTEXTS, **APP_MEMORY_PROPERTY_CONTEXTS}.items():
        if not any(line.split()[:1] == [name] for line in lines):
            lines.append(context)
    return "\n".join(lines) + "\n"


def with_zram_backing_context(fc_text):
    """Labels zram's old backing folder (ZRAM_BACKING_CONTEXT) and its backing device's mapping
    (ZRAM_BACKING_DEVICE_CONTEXT) in plat_file_contexts. A line the build already has for either
    path goes: a second specification for it would conflict."""
    paths = [ZRAM_BACKING_PATH, ZRAM_BACKING_DEVICE_PATH]
    lines = [line for line in fc_text.splitlines() if line.split()[:1] not in [[p] for p in paths]]
    lines += [ZRAM_BACKING_CONTEXT, ZRAM_BACKING_DEVICE_CONTEXT]
    return "\n".join(lines) + "\n"


def update_plat_file_contexts(fc_text):
    """Labels the su client dsa_su_exec in plat_file_contexts. A line the build already has
    for the same path goes: a second specification for it would conflict."""
    lines = [line for line in fc_text.splitlines() if line.split()[:1] != [SU_CLIENT_PATH]]
    lines.append(SU_CLIENT_CONTEXT)
    return "\n".join(lines) + "\n"


# The partitions' file contexts, in the order the Android build joins them into
# META/file_contexts.bin. The partition images are labelled from that file, not from these.
PARTITION_FILE_CONTEXTS = [
    "SYSTEM/etc/selinux/plat_file_contexts",
    "SYSTEM_EXT/etc/selinux/system_ext_file_contexts",
    "PRODUCT/etc/selinux/product_file_contexts",
    "VENDOR/etc/selinux/vendor_file_contexts",
    "ODM/etc/selinux/odm_file_contexts",
]


def compile_file_contexts(otatools, text):
    """META/file_contexts.bin made from `text`: compiled with otatools' sefcontext_compile
    when it has one, otherwise the text itself, which libselinux reads as text because it
    lacks the compiled form's magic number."""
    compiler = Path(otatools) / "bin/sefcontext_compile" if otatools else None
    if compiler is None or not compiler.exists():
        return text.encode()
    compiler.chmod(0o755)
    with tempfile.TemporaryDirectory() as tmp:
        source, out = Path(tmp) / "file_contexts", Path(tmp) / "file_contexts.bin"
        source.write_text(text)
        run(compiler, "-o", out, source)
        return out.read_bytes()


def add_filesystem_config(fs_config_text, rules):
    """Adds each rule (path uid gid mode capabilities) whose path the configuration lacks, and a
    line (root, 0755) for each folder above it that the configuration lacks too: a file DSA puts
    in a folder the partition does not have, as Android 16's system has no etc/default-permissions,
    otherwise stops mkfs.erofs ("failed to find system/etc/default-permissions in canned
    fs_config"). The partition's own top folder is always there."""
    lines = fs_config_text.splitlines()
    present = {line.split(" ", 1)[0] for line in lines}
    for rule in rules:
        path = rule.split(" ", 1)[0]
        parts = path.split("/")
        for depth in range(2, len(parts)):
            folder = "/".join(parts[:depth])
            if folder not in present:
                lines.append(f"{folder} 0 0 755 capabilities=0x0")
                present.add(folder)
        if path not in present:
            lines.append(rule)
            present.add(path)
    return "\n".join(lines) + ("\n" if lines else "")


def update_vendor_filesystem_config(fs_config_text, channeld=False, hwcomposer=False, power=False,
                                    codec2=False, audio=False, gnss=False, sensors=False,
                                    camera=False, keymint=False, bluetooth=False):
    """Adds filesystem configuration entries for the files DSA adds to vendor if not present."""
    lines = fs_config_text.splitlines()
    entries = [
        ("vendor/lib64/hw/vulkan.ranchu.so", "vendor/lib64/hw/vulkan.ranchu.so 0 0 644 capabilities=0x0"),
        ("vendor/lib64/libOpenglSystemCommon.so", "vendor/lib64/libOpenglSystemCommon.so 0 0 644 capabilities=0x0"),
        ("vendor/etc/init/dsa-memory.rc", "vendor/etc/init/dsa-memory.rc 0 0 644 capabilities=0x0"),
        ("vendor/etc/init/dsa-display.rc", "vendor/etc/init/dsa-display.rc 0 0 644 capabilities=0x0"),
        ("vendor/etc/display_settings.xml", "vendor/etc/display_settings.xml 0 0 644 capabilities=0x0"),
        ("vendor/etc/selinux/vendor_property_contexts",
         "vendor/etc/selinux/vendor_property_contexts 0 0 644 capabilities=0x0"),
        # Always labels Widevine's service, so it is always there.
        ("vendor/etc/selinux/vendor_service_contexts",
         "vendor/etc/selinux/vendor_service_contexts 0 0 644 capabilities=0x0"),
        ("vendor/etc/permissions/dsa-unavailable-features.xml",
         "vendor/etc/permissions/dsa-unavailable-features.xml 0 0 644 capabilities=0x0"),
    ]
    if channeld:
        entries += [
            ("vendor/bin/dsa-channeld", "vendor/bin/dsa-channeld 0 2000 755 capabilities=0x0"),
            ("vendor/etc/init/dsa-channeld.rc", "vendor/etc/init/dsa-channeld.rc 0 0 644 capabilities=0x0"),
            ("vendor/etc/vintf/manifest/dsa-channel.xml",
             "vendor/etc/vintf/manifest/dsa-channel.xml 0 0 644 capabilities=0x0"),
        ]
    if hwcomposer:
        entries += [
            ("vendor/bin/hw/dsa-hwcomposer", "vendor/bin/hw/dsa-hwcomposer 0 2000 755 capabilities=0x0"),
            ("vendor/etc/init/dsa-hwcomposer.rc", "vendor/etc/init/dsa-hwcomposer.rc 0 0 644 capabilities=0x0"),
            ("vendor/etc/vintf/manifest/dsa-hwcomposer.xml",
             "vendor/etc/vintf/manifest/dsa-hwcomposer.xml 0 0 644 capabilities=0x0"),
        ]
    for name in ((list(POWER_FILES) if power else []) + (list(CODEC2_FILES) if codec2 else [])
                 + (list(GNSS_FILES) if gnss else [])
                 + (list(BLUETOOTH_FILES) if bluetooth else [])
                 + (list(SENSORS_FILES) if sensors else [])
                 + (list(CAMERA_FILES) if camera else [])):
        path = name.lower()
        mode = "0 2000 755" if "/bin/" in path else "0 0 644"
        entries.append((path, f"{path} {mode} capabilities=0x0"))
    if audio:
        entries += [
            ("vendor/bin/hw/dsa-audio", "vendor/bin/hw/dsa-audio 0 2000 755 capabilities=0x0"),
            ("vendor/etc/init/dsa-audio.rc", "vendor/etc/init/dsa-audio.rc 0 0 644 capabilities=0x0"),
        ]
    if keymint:
        for name in KEYMINT_FILES + [KEYMINT_RC]:
            path = "vendor/" + name.split("/", 1)[1]
            mode = "0 2000 755" if "/bin/" in path else "0 0 644"
            entries.append((path, f"{path} {mode} capabilities=0x0"))
    for path, rule in entries:
        if not any(line.startswith(path + " ") for line in lines):
            lines.append(rule)
    return "\n".join(lines) + ("\n" if lines else "")


# Minimal socket permissions needed by guest gfxstream client connections.
GFXSTREAM_ALLOWED_PERMS = {
    "create", "connect", "read", "write", "getattr", "setopt", "getopt", "shutdown"
}
SEPOLICY_FRAGMENT = HERE / "sepolicy/graphics-vsock.cil"
CHANNELD_POLICY = HERE / "sepolicy/channeld.cil"
FILES_POLICY = HERE / "sepolicy/files.cil"
POWER_POLICY = HERE / "sepolicy/power.cil"
GNSS_POLICY = HERE / "sepolicy/gnss.cil"
BLUETOOTH_POLICY = HERE / "sepolicy/bluetooth.cil"
# The guest programs that reach dsa-channeld through the shared channel client
# (dsa/guest/channel_link). Each subscribes when servicemanager calls it back with the daemon's
# registration, a binder call SELinux refuses unless a rule lets servicemanager call the
# program's domain; refused, the program never hears of the daemon. Each entry names the
# program, the attribute its domain carries, the policy file in sepolicy/ that gives it the
# rule, and what is lost without it.
CHANNEL_CALLBACK_HALS = [
    ("dsa-hwcomposer", "hal_graphics_composer_server", "channeld.cil", "no task gets a window"),
    ("dsa-power", "hal_power_server", "power.cil", "the host never hears the guest's power hints"),
    ("dsa-health", "hal_health_server", "power.cil", "the guest's battery never follows the host's power"),
    ("dsa-gnss", "hal_gnss_server", "gnss.cil", "the guest's location never follows the host's"),
    ("dsa-bluetooth", "hal_bluetooth_server", "bluetooth.cil", "apps never reach the host's Bluetooth"),
]
CODEC2_POLICY = HERE / "sepolicy/codec2.cil"
SENSORS_POLICY = HERE / "sepolicy/sensors.cil"
# The sensors HAL's wake lock for its wake-up sensors' events, added only where the platform
# policy declares the type of /sys/power/wake_lock (sensors_wake_lock_policy).
SENSORS_WAKE_LOCK_POLICY = HERE / "sepolicy/sensors-wake-lock.cil"
CAMERA_POLICY = HERE / "sepolicy/camera.cil"
AGENT_POLICY = HERE / "sepolicy/agent.cil"
MEMORY_POLICY = HERE / "sepolicy/memory.cil"
GRAPHICS_MEMORY_POLICY = HERE / "sepolicy/graphics-memory.cil"
AUDIO_POLICY = HERE / "sepolicy/audio.cil"
ADB_POLICY = HERE / "sepolicy/adb.cil"
KERNEL_POLICY = HERE / "sepolicy/kernel.cil"
POWER_OFF_POLICY = HERE / "sepolicy/power-off.cil"
ARM_TRANSLATION_POLICY = HERE / "sepolicy/arm-translation.cil"
GAPPS_POLICY = HERE / "sepolicy/gapps.cil"
APP_MEMORY_POLICY = HERE / APP_MEMORY_POLICY_FILE
ADDONS_POLICY = HERE / "sepolicy/addons.cil"
WIDEVINE_POLICY = HERE / "sepolicy/widevine.cil"
WIDEVINE_HAL_POLICY = HERE / "sepolicy/widevine-hal.cil"
GPU_RESET_POLICY = HERE / "sepolicy/gpu-reset.cil"
SU_POLICY = HERE / "sepolicy/su.cil"
CACERTS_POLICY = HERE / "sepolicy/cacerts.cil"

# What root elevation needs of the policy, each with what goes wrong without it.
ROOT_ELEVATION_RULES = {
    "(allow untrusted_app_all dsa_su_exec (file (read open getattr map execute execute_no_trans)))":
        "apps cannot run the su client",
    "(allow untrusted_app_all dsa_su_socket (sock_file (write)))":
        "apps cannot reach the elevation helper's socket",
    "(allow untrusted_app_all dsa_su (unix_stream_socket (connectto)))":
        "apps cannot connect to the elevation helper",
    "(allow shell dsa_su_exec (file (read open getattr map execute execute_no_trans)))":
        "adb shell cannot run the su client",
    "(allow shell dsa_su_socket (sock_file (write)))":
        "adb shell cannot reach the elevation helper's socket",
    "(allow shell dsa_su (unix_stream_socket (connectto)))":
        "adb shell cannot connect to the elevation helper",
    "(typeattributeset mlstrustedsubject (dsa_su))":
        "the elevation helper is not mlstrustedsubject, so an app, which runs at an MLS level of its own, "
        "cannot connect to it",
    "(typeattributeset mlstrustedobject (dsa_su_socket))":
        "the elevation helper's socket is not mlstrustedobject, so an app cannot write it",
    "(allow dsa_channeld dsa_su (unix_stream_socket (connectto)))":
        "dsa-channeld cannot reach the elevation helper, so no su call reaches the host",
    "(allow dsa_channeld dsa_root_elevation_prop (property_service (set)))":
        "dsa-channeld cannot start the elevation helper",
    '(genfscon securityfs "/dsa_su" (u object_r dsa_su_control_file ((s0) (s0))))':
        "the su guard's control file is not labelled, so nothing may write it",
    "(allow init dsa_su_control_file (file (write open getattr)))":
        "init cannot hide su at boot, so every app sees it",
    "(allow dsa_su dsa_su_control_file (file (write open getattr)))":
        "the elevation helper cannot tell the su guard which apps may see su",
    "(typetransition dsa_su shell_exec process dsa_su_root)":
        "an approved command does not run in the root domain",
}


def root_elevation_policy_problems(plat_sepolicy_text):
    """Returns what is wrong with root elevation's policy in a platform policy that has the
    daemon: a rule of ROOT_ELEVATION_RULES it lacks, or a domain other than the one it
    belongs to that may enter the root domain, write the su guard or start the helper."""
    problems = [f"the SELinux policy lacks {rule}: {why}"
                for rule, why in ROOT_ELEVATION_RULES.items() if rule not in plat_sepolicy_text]
    # The approved command's domain is permissive, so the helper alone may lead into it.
    entries = re.findall(r"\(typetransition\s+(\S+)\s+\S+\s+process\s+dsa_su_root\s*\)", plat_sepolicy_text)
    entries += re.findall(r"\(allow\s+(\S+)\s+dsa_su_root\s+\(\s*process\s+\([^)]*\b(?:dyn)?transition\b",
                          plat_sepolicy_text)
    for source in sorted(set(entries) - {"dsa_su"}):
        problems.append(f"{source} may enter dsa_su_root, the approved command's root domain, which only the "
                        "elevation helper may")
    writers = re.findall(r"\(allow\s+(\S+)\s+dsa_su_control_file\s+\(\s*file\s+\([^)]*\b(?:write|append)\b",
                         plat_sepolicy_text)
    for subject in sorted(set(writers) - {"init", "dsa_su"}):
        problems.append(f"{subject} may write the su guard, which decides which apps see su")
    setters = re.findall(r"\(allow\s+(\S+)\s+dsa_root_elevation_prop\s+\(\s*property_service\s+\([^)]*\bset\b",
                         plat_sepolicy_text)
    for subject in sorted(set(setters) - {"dsa_channeld"}):
        problems.append(f"{subject} may start the elevation helper, which only dsa-channeld may")
    return problems


def root_elevation_problems(names, read):
    """Returns what an image with the daemon lacks for root elevation: its policy
    (root_elevation_policy_problems), the su client's label in the file contexts the system
    image is built from, the property that starts the helper, and the init script that hides su
    at boot and runs the helper with its sockets."""
    problems = []
    if SU_CLIENT_BINARY not in names:
        problems.append(f"{SU_CLIENT_BINARY} is missing, so apps that may elevate find no su client")
    if AOSP_XBIN_SU_BINARY in names:
        problems.append(f"{AOSP_XBIN_SU_BINARY} is in the image, so /system/xbin/su is not an absent file")
    if "SYSTEM/etc/selinux/plat_sepolicy.cil" in names:
        problems += root_elevation_policy_problems(read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode())
    if "META/file_contexts.bin" in names and b"dsa_su_exec" not in read("META/file_contexts.bin"):
        problems.append(f"META/file_contexts.bin does not label {SU_CLIENT_PATH} dsa_su_exec, so the system "
                        "image leaves the su client a file apps may not run")
    if PLAT_FILE_CONTEXTS in names and SU_CLIENT_CONTEXT not in read(PLAT_FILE_CONTEXTS).decode().splitlines():
        problems.append(f"{PLAT_FILE_CONTEXTS} does not label {SU_CLIENT_PATH} dsa_su_exec, so a restorecon "
                        "gives the su client another label")
    if VENDOR_PROPERTY_CONTEXTS in names and ROOT_ELEVATION_PROPERTY_CONTEXT not in read(
            VENDOR_PROPERTY_CONTEXTS).decode().splitlines():
        problems.append(f"vendor_property_contexts does not give {ROOT_ELEVATION_PROPERTY} its type, so "
                        "dsa-channeld cannot start the elevation helper")
    rc = read(CHANNELD_RC).decode() if CHANNELD_RC in names else ""
    for line, why in [
        (SU_HELPER_SERVICE, "init never starts the elevation helper"),
        ("seclabel u:r:dsa_su:s0", "the elevation helper does not run in its own domain"),
        ("socket dsa_su stream 0666 root root", "su has no socket to reach the helper on"),
        ("socket dsa_su_relay seqpacket 0660 root system", "dsa-channeld has no socket to reach the helper on"),
    ]:
        if line not in rc.splitlines() and f"    {line}" not in rc.splitlines():
            problems.append(f"{CHANNELD_RC} lacks \"{line}\", so {why}")
    guard = read(SU_GUARD_RC).decode() if SU_GUARD_RC in names else ""
    for line in ['write /sys/kernel/security/dsa_su/control "path /system/bin/su"',
                 "write /sys/kernel/security/dsa_su/control enable"]:
        if f"    {line}" not in guard.splitlines():
            problems.append(f"{SU_GUARD_RC} lacks \"{line}\", so su is not hidden at boot")
    if SYSTEM_FS_CONFIG in names:
        fs_config = read(SYSTEM_FS_CONFIG).decode().splitlines()
        xbin_rules = [line for line in fs_config if line.split()[:1] == ["system/xbin"]]
        if xbin_rules != ["system/xbin 0 2000 755 capabilities=0x0"]:
            problems.append(f"{SYSTEM_FS_CONFIG} does not make system/xbin mode 755, so looking up "
                            "/system/xbin/su returns EACCES instead of ENOENT")
        if any(line.split()[:1] == ["system/xbin/su"] for line in fs_config):
            problems.append(f"{SYSTEM_FS_CONFIG} still lists system/xbin/su")
    contexts = (read("VENDOR/etc/selinux/vendor_file_contexts").decode().splitlines()
                if "VENDOR/etc/selinux/vendor_file_contexts" in names else [])
    for _, context in SU_SOCKET_CONTEXTS:
        if context not in contexts:
            problems.append(f"vendor_file_contexts lacks \"{context}\", so init makes the socket with a label "
                            "its clients may not write")
    return problems


def dns_problems(names, read):
    """Returns what an image with the daemon lacks for the guest's DNS to be answered by the
    host's resolver: the redirect service that sends DNS queries to the daemon's stub, as root
    in its own domain and started whenever the daemon switches it, and the type of the property
    that switches it. A trigger of the vendor script on a service's state (init.svc.*) is named
    too: vendor_init may not read those properties, so init drops the whole action at boot."""
    problems = []
    rc = read(CHANNELD_RC).decode().splitlines() if CHANNELD_RC in names else []
    for line, why in [
        (DNS_REDIRECT_SERVICE, "the guest's DNS queries never reach the host's resolver"),
        ("    user root", "the packet filter cannot be changed"),
        ("    seclabel u:r:dsa_dns_redirect:s0", "the redirect runs outside its own domain"),
        (DNS_REDIRECT_TRIGGER, "nothing starts the redirect when the daemon switches it"),
    ]:
        if line not in rc:
            problems.append(f"{CHANNELD_RC} lacks \"{line.strip()}\", so {why}")
    for line in rc:
        if line.startswith("on ") and "property:init.svc." in line:
            problems.append(f"{CHANNELD_RC} has \"{line}\", which init drops as an unexported property "
                            "trigger, so nothing it lists ever runs")
    if VENDOR_PROPERTY_CONTEXTS in names and DNS_PROPERTY_CONTEXT not in read(
            VENDOR_PROPERTY_CONTEXTS).decode().splitlines():
        problems.append(f"vendor_property_contexts does not give {DNS_PROPERTY} its type, so the daemon "
                        "cannot switch the guest's DNS to the host's resolver")
    return problems


def keymint_key_problems(names, read):
    """Returns what an image with the daemon lacks for KeyMint's root key from the host: the
    service that fetches it, in its own domain as KeyMint's user, the system script that makes
    its tmpfs folder and starts it before KeyMint, the folder's label, and the policy that lets
    only KeyMint read the key."""
    problems = []
    rc = read(CHANNELD_RC).decode().splitlines() if CHANNELD_RC in names else []
    for line, why in [
        (KEYMINT_KEY_SERVICE, "nothing fetches KeyMint's root key from the host"),
        ("    user nobody", "the key file is not KeyMint's user's"),
        ("    group nobody system", "the helper cannot read the boot's secret in /proc/bootconfig, "
         "which is 0440 and readable by the system group alone, so it never reaches the host"),
        ("    seclabel u:r:dsa_keymint_key:s0", "the key is fetched outside its own domain"),
        ("    oneshot", "init would ask the host for the key again, which it refuses"),
    ]:
        if line not in rc:
            problems.append(f"{CHANNELD_RC} lacks \"{line.strip()}\", so {why}")
    if KEYMINT_KEY_RC not in names:
        problems.append(f"{KEYMINT_KEY_RC} is missing, so KeyMint's root key has no folder and is never fetched")
    else:
        script = read(KEYMINT_KEY_RC).decode().splitlines()
        for line in ["on init", f"    mkdir {KEYMINT_KEY_DIR} 0700 nobody nobody", "    start dsa_keymint_key"]:
            if line not in script:
                problems.append(f"{KEYMINT_KEY_RC} lacks \"{line.strip()}\", so the key is not there "
                                "before KeyMint starts")
        chown, start = KEYMINT_BOOTCONFIG_CHOWN, "    start dsa_keymint_key"
        if chown not in script or (start in script and script.index(chown) > script.index(start)):
            problems.append(f"{KEYMINT_KEY_RC} does not run \"{chown.strip()}\" before it starts the helper, so "
                            "/proc/bootconfig is still root's alone (init.rc gives it to the system group only "
                            "on boot), the helper cannot read the boot's secret, and vold reboots into recovery")
    contexts = (read("VENDOR/etc/selinux/vendor_file_contexts").decode().splitlines()
                if "VENDOR/etc/selinux/vendor_file_contexts" in names else [])
    if KEYMINT_KEY_CONTEXT not in contexts:
        problems.append(f"vendor_file_contexts lacks \"{KEYMINT_KEY_CONTEXT}\", so the key's folder has a "
                        "label other domains may read")
    if "SYSTEM/etc/selinux/plat_sepolicy.cil" in names:
        policy = read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
        for rule, why in [
            ("(typeattributeset domain (dsa_keymint_key))", "the key is fetched in no domain of its own"),
            ("(allow hal_keymint_server dsa_keymint_key_file (file (read open getattr)))",
             "KeyMint cannot read its key"),
        ]:
            if rule not in policy:
                problems.append(f"the SELinux policy lacks {rule}, so {why}")
        readers = re.findall(r"\(allow\s+(\S+)\s+dsa_keymint_key_file\s+\(\s*file\s+\(([^)]*)\)", policy)
        others = sorted({who for who, perms in readers if "read" in perms.split() and who != "hal_keymint_server"})
        if others:
            problems.append(f"the SELinux policy lets {', '.join(others)} read KeyMint's root key")
    return problems


def cacerts_problems(names, read):
    """Returns what an image with the daemon lacks for the host's root certificates among
    Android's system certificates: the setup service, the system script that makes the tmpfs
    folder, runs the setup and binds the copies over Android's folders, the folder's label, and
    the policy that lets the daemon write there and every domain read it."""
    problems = []
    rc = read(CHANNELD_RC).decode() if CHANNELD_RC in names else ""
    service = rc[rc.find(CACERTS_SERVICE):].split("\n\n", 1)[0].splitlines() if CACERTS_SERVICE in rc else []
    if not service:
        problems.append(f"{CHANNELD_RC} lacks \"{CACERTS_SERVICE}\", so nothing copies Android's certificates "
                        "into the folders the host's roots go in")
    for line, why in [
        ("    user system", "the daemon, which runs as system, cannot write the copies"),
        ("    oneshot", "init would copy the certificates again whenever the setup exits"),
    ]:
        if service and line not in service:
            problems.append(f"{CHANNELD_RC} lacks \"{line.strip()}\" for the setup, so {why}")
    if CACERTS_RC not in names:
        problems.append(f"{CACERTS_RC} is missing, so Android never trusts the root certificates the host added")
    else:
        script = read(CACERTS_RC).decode().splitlines()
        for line in CACERTS_SCRIPT:
            if line not in script:
                problems.append(f"{CACERTS_RC} lacks \"{line.strip()}\", so the host's root certificates do not "
                                "reach Android's system certificates before the zygote starts")
    contexts = (read("VENDOR/etc/selinux/vendor_file_contexts").decode().splitlines()
                if "VENDOR/etc/selinux/vendor_file_contexts" in names else [])
    if CACERTS_CONTEXT not in contexts:
        problems.append(f"vendor_file_contexts lacks \"{CACERTS_CONTEXT}\", so the certificate folders have a "
                        "label apps may not read and the daemon may not write")
    if "SYSTEM/etc/selinux/plat_sepolicy.cil" in names:
        policy = read("SYSTEM/etc/selinux/plat_sepolicy.cil").decode()
        for rule, why in CACERTS_RULES.items():
            if rule not in policy:
                problems.append(f"the SELinux policy lacks {rule}, so {why}")
        rules = re.findall(r"\(allow\s+(\S+)\s+dsa_cacerts_file\s+\(\s*file\s+\(([^)]*)\)", policy)
        others = sorted({who for who, perms in rules
                         if {"write", "create", "append"} & set(perms.split()) and who != "dsa_channeld"})
        if others:
            problems.append(f"the SELinux policy lets {', '.join(others)} write Android's system certificates")
    return problems


# What the host's root certificates need of the policy, each with what goes wrong without it.
CACERTS_RULES = {
    "(allow dsa_channeld dsa_cacerts_file (file (create read write open getattr setattr rename unlink)))":
        "the daemon cannot add or take away the host's root certificates",
    "(allow domain dsa_cacerts_file (file (read open getattr map)))":
        "apps cannot read Android's system certificates once the copies are bound over them",
    "(allow domain dsa_cacerts_file (dir (search getattr read open)))":
        "apps cannot look a certificate up in the bound folders",
    "(allow init dsa_cacerts_file (dir (create search getattr setattr open read write add_name relabelto mounton)))":
        "init cannot make the folder or bind it",
    "(allow init system_security_cacerts_file (dir (mounton)))":
        "init cannot bind the copies over Android's certificate folders",
}


# Shared memory is a memfd in the guest (memory.cil), labelled with the tmpfs type of the
# domain that made it. Each pair is a domain and a type of memfd it must be able to map, read
# and write, because the type's owner hands it such memfds over binder; a refused one fails
# the whole binder call that carried it. Android's own policy has these rules only for its
# memfd_file class, or none, because on a phone the memory comes from /dev/ashmem.
MEMFD_SHARING = [
    # An audio track's or a recording's control block, in the app and in the player service.
    ("appdomain", "audioserver_tmpfs"),
    ("mediaserver", "audioserver_tmpfs"),
    ("system_server", "audioserver_tmpfs"),
    # The shared buffer of a static track (SoundPool, the click sounds).
    ("audioserver", "appdomain_tmpfs"),
    ("audioserver", "system_server_tmpfs"),
    # The buffers of a remote media extractor and of the media player service.
    ("appdomain", "mediaextractor_tmpfs"),
    ("appdomain", "mediaserver_tmpfs"),
    ("mediaserver", "mediaextractor_tmpfs"),
    # The camera service's metadata queues.
    ("appdomain", "cameraserver_tmpfs"),
    # The audio HAL's end of audioserver's and system_server's queues.
    ("hal_audio_server", "audioserver_tmpfs"),
    ("hal_audio_server", "system_server_tmpfs"),
    # The codec services' buffer pool queues, in every codec client.
    ("hal_codec2_client", "dsa_codec2_tmpfs"),
    ("hal_codec2_server", "dsa_codec2_tmpfs"),
]
# The memfd types that reach apps. An app runs at an MLS level of its own, above the s0 the
# services run at, and may write a file below its level only when the file's type is
# mlstrustedobject; no allow rule lifts that constraint.
MEMFD_TO_APPS = ["audioserver_tmpfs", "mediaextractor_tmpfs", "mediaserver_tmpfs", "cameraserver_tmpfs",
                 "system_server_tmpfs", "dsa_codec2_tmpfs"]
MEMFD_PERMS = {"read", "write", "getattr", "map"}
# The sensors HAL's, when the image has DSA's (sensors.cil): the event queue and the wake lock
# queue the framework's sensor service makes and hands it in ISensors.initialize, and an app's
# direct channel.
MEMFD_SHARING_SENSORS = [
    ("hal_sensors_server", "system_server_tmpfs"),
    ("hal_sensors_server", "appdomain_tmpfs"),
]


def memfd_sharing_problems(plat_sepolicy_text, sharing=None, to_apps=None):
    """Returns what the policy refuses of the memfd sharing DSA's guest needs: a pair of
    MEMFD_SHARING without read, write, getattr and map on files, or a type of MEMFD_TO_APPS
    that is not mlstrustedobject."""
    sharing = MEMFD_SHARING if sharing is None else sharing
    to_apps = MEMFD_TO_APPS if to_apps is None else to_apps
    granted = {}
    for subject, target, perms in re.findall(r"\(allow\s+(\S+)\s+(\S+)\s+\(\s*file\s+\(([^)]*)\)\s*\)\s*\)",
                                              plat_sepolicy_text):
        granted.setdefault((subject, target), set()).update(perms.split())
    trusted = set()
    for members in re.findall(r"\(typeattributeset\s+mlstrustedobject\s+\(([^()]*)\)\s*\)", plat_sepolicy_text):
        trusted.update(members.split())
    problems = []
    for subject, target in sharing:
        missing = MEMFD_PERMS - granted.get((subject, target), set())
        if missing:
            problems.append(f"the SELinux policy does not let {subject} {' '.join(sorted(missing))} the "
                            f"memfds labelled {target}, so the binder calls that carry them fail")
    for target in to_apps:
        if target not in trusted:
            problems.append(f"{target} is not mlstrustedobject, so an app, which runs at an MLS level of its "
                            "own, cannot write the memfds it labels and every binder call that carries one fails")
    return problems


def narrow_vsock_neverallows(text):
    """Narrows neverallow rules on vsock_socket so apps can connect to host graphics."""
    pattern = re.compile(
        r"\(neverallow\s+([^\s()]+)\s+([^\s()]+)\s+\(\s*vsock_socket\s*\(([^)]*)\)\)\)"
    )

    def replace(m):
        src, tgt, perms_str = m.group(1), m.group(2), m.group(3)
        perms = [p for p in perms_str.split() if p not in GFXSTREAM_ALLOWED_PERMS]
        if not perms:
            return ""
        return f"(neverallow {src} {tgt} (vsock_socket ({' '.join(perms)})))"

    narrowed = pattern.sub(replace, text)

    cps_pattern = re.compile(
        r"\(classpermissionset\s+([^\s()]+)\s+\(\s*vsock_socket\s*\(([^)]*)\)\)\)"
    )

    def replace_cps(m):
        name, perms_str = m.group(1), m.group(2)
        perms = [p for p in perms_str.split() if p not in GFXSTREAM_ALLOWED_PERMS]
        if not perms:
            return ""
        return f"(classpermissionset {name} (vsock_socket ({' '.join(perms)})))"

    narrowed = cps_pattern.sub(replace_cps, narrowed)
    return re.sub(r"\n{3,}", "\n\n", narrowed)


def userfaultfd_getattr_rules(plat_sepolicy_text):
    """Lets each domain the platform gives a userfaultfd of its own (every app domain,
    system_server, zygote) stat it, as it may already create, read and ask it ioctls. The
    platform's rules leave getattr out, so each app's log showed a denial on
    anon_inode:[userfaultfd] (ART's, and the Vulkan driver's write protection makes another).
    Only the domain's own type: the platform forbids every other domain its userfaultfds."""
    rules = []
    for source, target, created in re.findall(
            r'\(typetransition\s+(\S+)\s+(\S+)\s+anon_inode\s+"?\[userfaultfd\]"?\s+([^\s()]+)\s*\)',
            plat_sepolicy_text):
        rule = f"(allow {source} {created} (anon_inode (getattr)))"
        if source == target and rule not in rules:
            rules.append(rule)
    return "\n" + "\n".join(rules) + "\n" if rules else ""


def with_versioned_app_domains(rules_text, plat_sepolicy_text):
    """Gives each rule of `rules_text` that names platform_app the same rule for every
    platform_app_<sdk> domain the platform policy declares. Android 17 runs a platform app that
    targets SDK 36 or later in platform_app_<sdk>, not platform_app, so the agent (which targets
    36) was refused everything DSA's policy grants it, the control channel first. Android 16 has
    no such domain, and its rules stay as they are."""
    domains = sorted(set(re.findall(r"\((?:type|typeattribute) (platform_app_\d+)\)", plat_sepolicy_text)))
    if not domains:
        return rules_text
    word = re.compile(r"\bplatform_app\b")
    out = []
    for line in rules_text.splitlines():
        out.append(line)
        if not line.lstrip().startswith(";") and word.search(line):
            out.extend(word.sub(domain, line) for domain in domains)
    return "\n".join(out) + ("\n" if rules_text.endswith("\n") else "")


def patch_plat_sepolicy(plat_sepolicy_text, fragment_text):
    """Narrows neverallows on vsock_socket and appends the graphics vsock policy rules."""
    narrowed = narrow_vsock_neverallows(plat_sepolicy_text)
    rules = []
    for line in fragment_text.splitlines():
        line = line.strip()
        if not line or line.startswith(";"):
            continue
        m = re.match(r"\(allow\s+([^\s()]+)", line)
        if m:
            subject = m.group(1)
            if subject in plat_sepolicy_text:
                rules.append(line)
        else:
            rules.append(line)
    return narrowed.rstrip() + "\n\n" + "\n".join(rules) + "\n"


def compute_plat_sepolicy_sha256(plat_sepolicy_bytes, mapping_bytes):
    """Computes the SHA-256 hash of plat_sepolicy.cil concatenated with the mapping file."""
    h = hashlib.sha256()
    h.update(plat_sepolicy_bytes)
    h.update(mapping_bytes)
    return h.hexdigest() + "\n"


def policy_sources(cil_map, vendor_version, genfs_version):
    """Lists the policy files init compiles at boot, in its order.

    The policy must be built from exactly these: every partition names its mapping file after
    the same version, and the build also carries mapping and genfs files for versions this
    vendor does not use. Mixing those in, or letting one partition's mapping stand in for
    another's, leaves the vendor policy's versioned types mapped to nothing."""
    keys = [
        "SYSTEM/etc/selinux/plat_sepolicy.cil",
        f"SYSTEM/etc/selinux/mapping/{vendor_version}.cil",
        f"SYSTEM/etc/selinux/mapping/{vendor_version}.compat.cil",
        "SYSTEM_EXT/etc/selinux/system_ext_sepolicy.cil",
        f"SYSTEM_EXT/etc/selinux/mapping/{vendor_version}.cil",
        f"SYSTEM_EXT/etc/selinux/mapping/{vendor_version}.compat.cil",
        "PRODUCT/etc/selinux/product_sepolicy.cil",
        f"PRODUCT/etc/selinux/mapping/{vendor_version}.cil",
        "VENDOR/etc/selinux/plat_pub_versioned.cil",
        "VENDOR/etc/selinux/vendor_sepolicy.cil",
        "ODM/etc/selinux/odm_sepolicy.cil",
        f"SYSTEM/etc/selinux/plat_sepolicy_genfs_{genfs_version}.cil",
    ]
    return [key for key in keys if key in cil_map]


def conflicting_genfscon(policy_text):
    """The (filesystem, path) pairs that genfscon labels with two different contexts. secilc
    refuses a policy with any, so init cannot load it and Android does not boot."""
    labels = {}
    twice = []
    for m in re.finditer(r'^\(genfscon\s+(\S+)\s+"?([^"\s]+)"?\s+(.*)$', policy_text, re.M):
        pair = (m.group(1), m.group(2))
        context = " ".join(m.group(3).split())
        if pair in labels and labels[pair] != context and pair not in twice:
            twice.append(pair)
        labels.setdefault(pair, context)
    return twice


def recompile_precompiled_sepolicy(otatools, cil_map, vendor_version, genfs_version, work_dir=None):
    """Recompiles precompiled_sepolicy with secilc from otatools if available."""
    if not otatools:
        return None
    secilc = Path(otatools) / "bin/secilc"
    if not secilc.exists():
        return None
    if not os.access(secilc, os.X_OK):
        try:
            secilc.chmod(0o755)
        except OSError:
            pass
    if not os.access(secilc, os.X_OK):
        return None

    with tempfile.TemporaryDirectory(dir=work_dir) as tmp:
        tmp_path = Path(tmp)
        cil_paths = []
        for key in policy_sources(cil_map, vendor_version, genfs_version):
            # Kept under the partition's path: the mapping files share one name.
            f = tmp_path / key
            f.parent.mkdir(parents=True, exist_ok=True)
            f.write_bytes(cil_map[key])
            cil_paths.append(str(f))

        out_policy = tmp_path / "precompiled_sepolicy"
        cmd = [
            str(secilc),
            "-m",
            "-M", "true",
            "-G",
            "-N",
            "-c", "30",
            "-o", str(out_policy),
            "-f", "/dev/null",
            *cil_paths,
        ]
        try:
            res = subprocess.run(cmd, capture_output=True, text=True)
            if res.returncode == 0 and out_policy.exists():
                return out_policy.read_bytes()
            # init compiles the same CIL at boot when the precompiled policy does not match, and
            # would fail the same way, so an image that fails here would not boot.
            raise SystemExit(f"the SELinux policy does not compile (secilc code {res.returncode}), "
                             f"so Android would not boot: {res.stderr.strip()}")
        except Exception as e:
            print(f"Could not execute secilc: {e}")
        return None


def modify(source, dest, graphics_library=None, vulkan_driver=None, otatools=None, channeld=None,
           agent=None, hwcomposer=None, framework_overlay=None, settings_overlay=None, power_hal=None,
           codec2=None, audio=None, gnss_hal=None, bluetooth_hal=None,
           sensors=None, camera=None, arm_translation=None, framework=None, overlays=None, su_client=None,
           arch=None, uncompressed_erofs=False, dxg_drivers=None, default_apps_payloads=None):
    """Copies target_files, removing the shell apps and the published kernel modules,
    switching to a user build and adding the Hyper-V mount table, the control channel
    daemon when `channeld` names one, the agent when `agent` names its APK, DSA's
    composer in place of Cuttlefish's when `hwcomposer` names one, the framework overlay
    when `framework_overlay` names its APK, the Settings overlay when `settings_overlay`
    names its APK, and DSA's power and health HALs in place of
    Cuttlefish's when `power_hal` names the folder that holds dsa-power and dsa-health, and
    DSA's codec HAL, whose video decoders decode on the host's GPU, when `codec2` names it,
    and DSA's GNSS HAL, which gives the guest the host's location, in place of Cuttlefish's
    when `gnss_hal` names it, and DSA's Bluetooth HAL, which lends the host's Bluetooth, with the
    Bluetooth features it brings back, when `bluetooth_hal` names it, and DSA's sensors HAL in
    place of Cuttlefish's when `sensors`
    names it, and DSA's camera HAL, which lends the host's cameras, in place of Cuttlefish's
    emulated cameras when `camera` names it, and the default ARM translation package's system
    image when `arm_translation` names the package's folder, and the patched framework's files
    in place of the build's own when `framework` maps their target_files names to their bytes,
    and the other system screen overlays (DESIGN_OVERLAYS) that `overlays` maps from their file
    names to their APKs. An image for `arch` x86_64 (the default) gets the empty folders, the
    empty file and the links a translation package is reached through; every image gets the
    folders the Google apps are laid over that the build lacks. Every image gets the mount table
    of the host's direct-mapped mode beside fstab.dsa (DIRECT_MAPPED_FSTAB); with
    `uncompressed_erofs` the read-only partitions are built uncompressed, so that mode maps
    every file (UNCOMPRESSED_EROFS_PROPS). With `dxg_drivers`, the folder of the dxg graphics
    drivers (DXG_DRIVER_FILES), the image carries them for a boot that asks for them. With
    `default_apps_payloads`, the default apps' APKs by their target_files names
    (load_default_apps), the image carries them with their configuration, in place of the AOSP
    apps they replace."""
    apps_in_image = [app for app in image_apps() if app["image"] in (default_apps_payloads or {})]
    # The default apps get their own configuration; the system screens keep the build's.
    default_apps_in_image = [app for app in apps_in_image if app.get("role") not in IN_PLACE_ROLES]
    permission_controller_payload = None
    # The module apps inside an APEX, by image path: each with the APK built from dsa/apps.
    apex_app_payloads = {}
    if default_apps_payloads is not None:
        default_apps_payloads = dict(default_apps_payloads)
        # PermissionController goes into the permission APEX, not to a path of its own.
        permission_controller_payload = default_apps_payloads.pop(PERMISSION_CONTROLLER_IMAGE, None)
        # So does the Bluetooth app into the Bluetooth APEX.
        for app in module_apps():
            if in_apex(app) and app["image"] in default_apps_payloads:
                apex_app_payloads[app["image"]] = (app, default_apps_payloads.pop(app["image"]))
        unknown = sorted(set(default_apps_payloads) - {app["image"] for app in image_apps()})
        if unknown:
            raise ValueError(f"{', '.join(unknown)} is not where apps.json puts a default app")
    fstab = (HERE / "fstab.dsa").read_bytes()
    mapped_fstab = direct_mapped_fstab(fstab.decode()).encode()
    dxg_payloads = checked_dxg_drivers(dxg_drivers, arch or DEFAULT_ARCH) if dxg_drivers else None
    default_translator = (Path(arm_translation) / ARM_TRANSLATION_IMAGE).read_bytes() if arm_translation else None
    graphics_payload = Path(graphics_library).read_bytes() if graphics_library else None
    vulkan_payload = Path(vulkan_driver).read_bytes() if vulkan_driver else None
    channeld_payload = Path(channeld).read_bytes() if channeld else None
    su_payload = Path(su_client).read_bytes() if su_client else None
    if su_payload is not None and channeld_payload is None:
        raise ValueError("the su client requires the control channel daemon")
    agent_payload = Path(agent).read_bytes() if agent else None
    hwcomposer_payload = Path(hwcomposer).read_bytes() if hwcomposer else None
    overlay_payload = Path(framework_overlay).read_bytes() if framework_overlay else None
    settings_overlay_payload = Path(settings_overlay).read_bytes() if settings_overlay else None
    design_payloads = {name: Path(apk).read_bytes() for name, apk in (overlays or {}).items()}
    has_hwcomposer = hwcomposer_payload is not None
    power_payloads = None
    if power_hal is not None:
        if channeld is None:
            raise ValueError("the power and health HALs reach the host through dsa-channeld; "
                             "give --channeld too")
        power_payloads = {
            name: (Path(power_hal) / Path(name).name).read_bytes() if source is None else source.read_bytes()
            for name, source in POWER_FILES.items()
        }
    has_power = power_payloads is not None
    codec2_payloads = None
    if codec2 is not None:
        codec2_payloads = {
            name: Path(codec2).read_bytes() if source is None else source.read_bytes()
            for name, source in CODEC2_FILES.items()
        }
    has_codec2 = codec2_payloads is not None
    audio_payload = Path(audio).read_bytes() if audio else None
    has_audio = audio_payload is not None
    gnss_payloads = None
    if gnss_hal is not None:
        if channeld is None:
            raise ValueError("the GNSS HAL reaches the host through dsa-channeld; give --channeld too")
        gnss_payloads = {
            name: Path(gnss_hal).read_bytes() if source is None else source.read_bytes()
            for name, source in GNSS_FILES.items()
        }
    has_gnss = gnss_payloads is not None
    bluetooth_payloads = None
    if bluetooth_hal is not None:
        if channeld is None:
            raise ValueError("the Bluetooth HAL reaches the host through dsa-channeld; give --channeld too")
        bluetooth_payloads = {
            name: Path(bluetooth_hal).read_bytes() if source is None else source.read_bytes()
            for name, source in BLUETOOTH_FILES.items()
        }
    has_bluetooth = bluetooth_payloads is not None
    sensors_payloads = None
    if sensors is not None:
        sensors_payloads = {
            name: Path(sensors).read_bytes() if source is None else source.read_bytes()
            for name, source in SENSORS_FILES.items()
        }
    has_sensors = sensors_payloads is not None
    camera_payloads = None
    if camera is not None:
        camera_payloads = {
            name: Path(camera).read_bytes() if source is None else source.read_bytes()
            for name, source in CAMERA_FILES.items()
        }
    has_camera = camera_payloads is not None
    # DSA's KeyMint, when the framework build has it, in place of the KeyMint APEX.
    has_keymint = framework is not None and framework_has_keymint(framework)
    build_tag = image_build_tag([
        graphics_payload, vulkan_payload, channeld_payload, agent_payload, hwcomposer_payload,
        overlay_payload, settings_overlay_payload, *design_payloads.values(),
        *(power_payloads or {}).values(), *(codec2_payloads or {}).values(),
        audio_payload, *(gnss_payloads or {}).values(), *(bluetooth_payloads or {}).values(),
        *(sensors_payloads or {}).values(),
        *(camera_payloads or {}).values(), *(framework or {}).values(),
        *(dxg_payloads or {}).values(), *(default_apps_payloads or {}).values(),
    ])
    replaced_framework = set()
    replaced_graphics_payload = False
    replaced_vulkan_payload = False
    kept_modules = re.compile(r"^(VENDOR_BOOT/RAMDISK|VENDOR_DLKM|SYSTEM_DLKM)/lib/modules/.*\.ko$")

    fragment_text = SEPOLICY_FRAGMENT.read_text() if SEPOLICY_FRAGMENT.exists() else ""
    cil_map = {}
    new_plat_bytes = None
    new_sha256 = None
    recompiled_policy = None

    if agent_payload is not None:
        with zipfile.ZipFile(source) as z:
            if SYSTEM_EXT_FS_CONFIG not in z.namelist():
                raise ValueError(f"target_files has no {SYSTEM_EXT_FS_CONFIG}, so there is no system_ext "
                                 "partition to install the agent in")

    if has_keymint:
        with zipfile.ZipFile(source) as z:
            problems = keymint_library_problems(framework[KEYMINT_BINARY], set(z.namelist()) | set(framework))
        if problems:
            raise ValueError("; ".join(problems))

    if has_bluetooth:
        with zipfile.ZipFile(source) as z:
            problems = bluetooth_library_problems(bluetooth_payloads["VENDOR/bin/hw/dsa-bluetooth"], z.namelist())
        if problems:
            raise ValueError("; ".join(problems))

    if dxg_payloads is not None:
        with zipfile.ZipFile(source) as z:
            problems = dxg_library_problems(dxg_payloads, z.namelist())
        if problems:
            raise ValueError("; ".join(problems))

    with zipfile.ZipFile(source) as zin, zipfile.ZipFile(dest, "w", zipfile.ZIP_STORED, allowZip64=True) as zout:
        names = set(zin.namelist())
        # Where a translation package is bound (x86_64 only), and the folders the Google apps
        # are laid over that the build lacks: both added empty, with their file modes.
        reach = (arch or DEFAULT_ARCH) == "x86_64"
        if reach:
            conflicts = arm_translation_reach_conflicts(names)
            if conflicts:
                raise ValueError("; ".join(conflicts))
        added_gapps_folders = missing_folders(names, gapps_folders())
        vendor_policy_name = "VENDOR/etc/selinux/vendor_sepolicy.cil"
        widevine_hal = needs_widevine_hal_policy(
            zin.read(vendor_policy_name).decode(errors="replace") if vendor_policy_name in names else None)
        added_fs_config = {}
        if reach:
            for config, rules in ARM_TRANSLATION_REACH_FS_CONFIG.items():
                added_fs_config.setdefault(config, []).extend(rules)
        for folder in added_gapps_folders:
            config = GAPPS_PARTITION_FS_CONFIG[folder.split("/", 1)[0]]
            added_fs_config.setdefault(config, []).append(f"{fs_config_path(folder)} 0 0 755 capabilities=0x0")
        if default_apps_payloads is not None:
            # A default app replaced in place (DocumentsUI) keeps the build's own lines.
            added_fs_config.setdefault(SYSTEM_FS_CONFIG, []).extend(
                default_apps_fs_config([app for app in default_apps_in_image if app["image"] not in names]))
        for name in names:
            if name.endswith(".cil"):
                cil_map[name] = zin.read(name)

        if "SYSTEM/etc/selinux/plat_sepolicy.cil" in cil_map:
            plat_orig = cil_map["SYSTEM/etc/selinux/plat_sepolicy.cil"].decode()
            plat_patched = patch_plat_sepolicy(plat_orig, fragment_text)
            # The memory controls the vendor scripts write, and the reclaim property.
            plat_patched += "\n" + memory_policy(plat_orig)
            # The Vulkan driver asking the kernel which pages of its copies an app wrote.
            plat_patched += "\n" + GRAPHICS_MEMORY_POLICY.read_text()
            plat_patched += userfaultfd_getattr_rules(plat_orig)
            # adbd listening on vsock, and the property that starts it.
            plat_patched += "\n" + ADB_POLICY.read_text()
            # The kernel thread whose devtmpfs nodes nothing uses.
            plat_patched += "\n" + KERNEL_POLICY.read_text()
            plat_patched += "\n" + POWER_OFF_POLICY.read_text()
            # init mounting a user's ARM translation package over /system.
            plat_patched += "\n" + ARM_TRANSLATION_POLICY.read_text()
            # init laying a user's Google apps over /product and /system_ext.
            plat_patched += "\n" + GAPPS_POLICY.read_text()
            # The agent's trim, compaction and compile requests for the apps the user uses.
            plat_patched += "\n" + APP_MEMORY_POLICY.read_text()
            # init mounting the user's add-on disk, which those images are on.
            plat_patched += "\n" + ADDONS_POLICY.read_text()
            # init laying a user's Widevine module over /vendor/apex, and its service's types
            # where the vendor policy has none.
            plat_patched += "\n" + WIDEVINE_POLICY.read_text()
            if widevine_hal:
                plat_patched += "\n" + WIDEVINE_HAL_POLICY.read_text()
            if framework is not None:
                # SurfaceFlinger telling the apps about a GPU reset.
                plat_patched += "\n" + GPU_RESET_POLICY.read_text()
            if channeld_payload is not None:
                # Its rules name the domain they declare, so they go in whole.
                plat_patched += "\n" + CHANNELD_POLICY.read_text()
                # The daemon's file sharing jobs, which name its program's label.
                plat_patched += "\n" + FILES_POLICY.read_text()
                # Root elevation: the su client, and the elevation helper, which is the
                # daemon's program in a mode of its own, with its sockets.
                plat_patched += "\n" + SU_POLICY.read_text()
                # The host's root certificates among Android's system certificates.
                plat_patched += "\n" + CACERTS_POLICY.read_text()
            if has_power:
                # The power and health HALs reach the daemon.
                plat_patched += "\n" + POWER_POLICY.read_text()
            if has_codec2:
                # The codec HAL reaches the host's video port.
                plat_patched += "\n" + CODEC2_POLICY.read_text()
            if has_audio:
                # The audio module's socket to the host.
                plat_patched += "\n" + AUDIO_POLICY.read_text()
            if has_gnss:
                # The GNSS HAL reaches the daemon.
                plat_patched += "\n" + GNSS_POLICY.read_text()
            if has_bluetooth:
                # The Bluetooth HAL reaches the daemon.
                plat_patched += "\n" + BLUETOOTH_POLICY.read_text()
            if has_sensors:
                # The sensors HAL reaches the host's sensor port, and holds a wake lock for
                # its wake-up sensors' events.
                plat_patched += "\n" + SENSORS_POLICY.read_text()
                plat_patched += sensors_wake_lock_policy(plat_patched)
            if has_camera:
                # The camera HAL reaches the host's camera port.
                plat_patched += "\n" + CAMERA_POLICY.read_text()
            if agent_payload is not None:
                # What the agent needs to put the guest into Doze.
                plat_patched += "\n" + AGENT_POLICY.read_text()
            # DSA's rules for platform_app hold for Android 17's per-SDK app domains too.
            base = len(narrow_vsock_neverallows(plat_orig).rstrip())
            plat_patched = plat_patched[:base] + with_versioned_app_domains(plat_patched[base:], plat_orig)
            twice = conflicting_genfscon(plat_patched)
            if twice:
                raise SystemExit(
                    "the SELinux policy labels these paths twice, so secilc would refuse it and "
                    "Android would not boot: " + ", ".join(f"{fs} {path}" for fs, path in twice)
                )
            new_plat_bytes = plat_patched.encode()
            cil_map["SYSTEM/etc/selinux/plat_sepolicy.cil"] = new_plat_bytes

            mapping_bytes = b""
            vers = None
            if "VENDOR/etc/selinux/plat_sepolicy_vers.txt" in names:
                vers = zin.read("VENDOR/etc/selinux/plat_sepolicy_vers.txt").decode().strip()
                mapping_key = f"SYSTEM/etc/selinux/mapping/{vers}.cil"
                if mapping_key in cil_map:
                    mapping_bytes = cil_map[mapping_key]
            if not mapping_bytes:
                for k in cil_map:
                    if k.startswith("SYSTEM/etc/selinux/mapping/") and k.endswith(".cil"):
                        mapping_bytes = cil_map[k]
                        break

            new_sha256 = compute_plat_sepolicy_sha256(new_plat_bytes, mapping_bytes)
            # init reads the genfs version from the vendor and uses this one when it is absent.
            genfs_version = "202404"
            if "VENDOR/etc/selinux/genfs_labels_version.txt" in names:
                genfs_version = zin.read("VENDOR/etc/selinux/genfs_labels_version.txt").decode().strip()
            if vers:
                recompiled_policy = recompile_precompiled_sepolicy(otatools, cil_map, vers, genfs_version)

        # The partition images are labelled from META/file_contexts.bin, so the labels added
        # to vendor_file_contexts reach the image only once that is rebuilt from them.
        file_contexts = []
        for name in PARTITION_FILE_CONTEXTS:
            text = zin.read(name).decode() if name in names else ""
            if name == PLAT_FILE_CONTEXTS:
                text = with_zram_backing_context(text)
            if name == PLAT_FILE_CONTEXTS and channeld_payload is not None:
                text = update_plat_file_contexts(text)
            if name == "VENDOR/etc/selinux/vendor_file_contexts":
                text = update_vendor_file_contexts(text, channeld_payload is not None, has_hwcomposer,
                                                   has_power, codec2=has_codec2, audio=has_audio, gnss=has_gnss, sensors=has_sensors, camera=has_camera, keymint=has_keymint, bluetooth=has_bluetooth,
                                                   dxg=dxg_payloads)
            file_contexts.append(text if text.endswith("\n") or not text else text + "\n")
        compiled_file_contexts = compile_file_contexts(otatools, "".join(file_contexts))
        # A new /data made small: the ext4 the guest lays on a wiped /data partition, made with
        # this build's own mke2fs, its mke2fs.conf and its file contexts, as fs_mgr would.
        data_template = None
        if otatools is not None and channeld_payload is not None:
            if DATA_TEMPLATE_MKE2FS_CONF not in names:
                raise ValueError(f"target_files has no {DATA_TEMPLATE_MKE2FS_CONF}, which fs_mgr "
                                 "formats /data with; the /data template needs it")
            data_template = make_data_template(otatools, zin.read(DATA_TEMPLATE_MKE2FS_CONF),
                                               compiled_file_contexts)

        # Every other variant of a module whose APEX goes: apexd would activate it instead.
        removed_variants = set(replaced_apex_variants(
            names, zin.read, removed_apexes(has_hwcomposer, has_power, has_gnss, has_sensors, has_camera)))
        removed_variant_stems = {apex_file_stem(name) for name in removed_variants}
        # What the published build compiled, for the apps the image keeps: compile_apps
        # compiles an app again once its dex no longer matches, and the checks hold the image
        # to it. It is read before the members are copied: writestr takes each member's
        # ZipInfo and points it into the new archive, so a member read from zin after it is
        # copied would be looked for at the wrong place.
        prebuilt = {apk: entry for apk, entry in prebuilt_oat(names, zin.read).items()
                    if not removed(apk, has_hwcomposer, has_power, has_gnss, has_sensors, has_camera)}
        for info in zin.infolist():
            name = info.filename
            if name == SU_CLIENT_BINARY and su_payload is not None:
                continue
            if dxg_payloads is not None and name in dxg_payloads:
                # A library the drivers bring in place of the build's own; written below.
                continue
            if name == AOSP_XBIN_SU_BINARY and channeld_payload is not None:
                continue
            if (removed(name, has_hwcomposer, has_power, has_gnss, has_sensors, has_camera)
                    or name in removed_variants
                    or (default_apps_payloads is not None and replaced_by_default_apps(name))):
                if name.endswith((".apk", ".apex", ".capex")):
                    print(f"removing {name}", flush=True)
                continue
            if name == DISPLAY_SETTINGS or name in DISPLAY_SETTINGS_SHADOWS:
                # The guest's display settings are DSA's own, written below; a product file
                # would replace them.
                continue
            if (has_sensors and name.startswith("VENDOR/etc/vintf/manifest/")
                    and other_sensors_manifest(name, zin.read(name))):
                print(f"removing {name}, which declares another sensors HAL", flush=True)
                continue
            if kept_modules.match(name):
                continue
            if name.startswith(PARTITION_IMAGES_FOLDER):
                # Rebuilt after signing from the modified contents.
                continue
            if name.endswith("/etc/selinux/precompiled_sepolicy"):
                if recompiled_policy is not None:
                    data = recompiled_policy
                else:
                    continue  # Delete precompiled_sepolicy so the device compiles it at boot.
            elif name == "SYSTEM/etc/selinux/plat_sepolicy.cil" and new_plat_bytes is not None:
                data = new_plat_bytes
            elif new_sha256 is not None and name in {
                "SYSTEM/etc/selinux/plat_sepolicy_and_mapping.sha256",
                "VENDOR/etc/selinux/precompiled_sepolicy.plat_sepolicy_and_mapping.sha256",
                "ODM/etc/selinux/precompiled_sepolicy.plat_sepolicy_and_mapping.sha256",
            }:
                data = new_sha256.encode()
            elif name == "META/file_contexts.bin":
                data = compiled_file_contexts
            elif name == GFXSTREAM_LIBRARY and graphics_payload is not None:
                data = graphics_payload
                replaced_graphics_payload = True
            elif name == VULKAN_RANCHU_LIBRARY and vulkan_payload is not None:
                data = vulkan_payload
                replaced_vulkan_payload = True
            elif framework is not None and name in framework:
                data = framework[name]
                replaced_framework.add(name)
            elif default_apps_payloads is not None and name in default_apps_payloads:
                # A default app or a system screen in the published app's place (DocumentsUI,
                # Settings, PackageInstaller, IntentResolver). Settings still gets its edits.
                print(f"replacing {name} with the app built from dsa/apps", flush=True)
                data = default_apps_payloads.pop(name)
                if name.endswith(SETTINGS_APK):
                    data = edit_settings_apk(data, name, bluetooth=has_bluetooth)
            else:
                data = zin.read(name)
                if name in PROP_FILES:
                    data = edit_props(data.decode(), codec2=has_codec2,
                                      vendor=name in VENDOR_PROP_FILES,
                                      build_tag=build_tag,
                                      product=name == PRODUCT_PROP_FILE,
                                      network=name == NETWORK_PROPS_FILE).encode()
                    if name == ARM_TRANSLATION_PRODUCT_PROPS:
                        product = data.decode()
                        if dxg_payloads is not None:
                            product = add_dxg_imports(product)
                        data = add_arm_translation_import(add_gapps_import(product)).encode()
                elif name in IDENTITY_PROP_FILES:
                    data = edit_identity(data.decode(), build_tag=build_tag).encode()
                elif name.rsplit("/", 1)[-1].startswith("fstab.") and kernel_disk_names(data.decode(errors="replace")):
                    data = without_kernel_disk_entries(data.decode()).encode()
                elif name == WIFI_RC:
                    data = edit_wifi_rc(data.decode()).encode()
                elif name == PRELOADED_CLASSES:
                    stock = data.decode()
                    data = edit_preloaded_classes(stock).encode()
                    print(f"{name}: the zygote preloads {preload_count(data.decode())} of the build's "
                          f"{preload_count(stock)} classes", flush=True)
                elif name == DXG_UEVENTD and dxg_payloads is not None:
                    data = add_dxg_ueventd_rule(data.decode()).encode()
                elif name.endswith(SETTINGS_APK):
                    data = edit_settings_apk(data, name, bluetooth=has_bluetooth)
                elif name.endswith(tuple(BOOT_RECEIVER_FREE_APKS)):
                    data = edit_boot_receivers(data, name)
                elif name == SERVICES_JAR:
                    data = edit_services_jar(data, name)
                elif name in PERMISSION_APEXES:
                    data = edit_permission_apex(data, name, otatools, Path(dest).parent,
                                                replacement=permission_controller_payload)
                elif apex_app_for(name, apex_app_payloads) is not None:
                    app, apk = apex_app_for(name, apex_app_payloads)
                    data = edit_apex_app(data, name, app, otatools, Path(dest).parent, apk)
                elif name.endswith("lib/modules/modules.load") or name.endswith("lib/modules/modules.dep"):
                    data = b""
                elif name == "META/apexkeys.txt":
                    data = b"".join(
                        line + b"\n" for line in data.splitlines()
                        if not any(f'name="{a}.apex"' in line.decode()
                                   for a in removed_apexes(has_hwcomposer, has_power, has_gnss, has_sensors, has_camera)
                                   + sorted(removed_variant_stems))
                    )
                elif name == "META/apkcerts.txt":
                    data = b"".join(
                        line + b"\n" for line in data.splitlines()
                        if not any(f'name="{a}.apk"' in line.decode()
                                   for a in REMOVED_APPS + ["DsaAgent"]
                                   + [Path(overlay).stem for overlay in SYSTEM_OVERLAY_FILES]
                                   + ([Path(app["image"]).stem for app in apps_in_image if not in_apex(app)]
                                      + [r for app in default_apps() for r in app["replaces"]]
                                      if default_apps_payloads is not None else []))
                    )
                    for app in apps_in_image:
                        if not in_apex(app):
                            data += default_app_apkcerts(app).encode() + b"\n"
                    if agent_payload is not None:
                        data += AGENT_APKCERTS.encode() + b"\n"
                    if overlay_payload is not None:
                        data += FRAMEWORK_OVERLAY_APKCERTS.encode() + b"\n"
                    if settings_overlay_payload is not None:
                        data += SETTINGS_OVERLAY_APKCERTS.encode() + b"\n"
                    for overlay_name in design_payloads:
                        data += overlay_apkcerts(overlay_name).encode() + b"\n"
                elif name == SYSTEM_FS_CONFIG:
                    dropped = (["system/xbin", "system/xbin/su"] if channeld_payload is not None else []) + (
                        ["system/bin/su"] if su_payload is not None else [])
                    if dropped:
                        lines = [line for line in data.decode().splitlines()
                                 if line.split()[:1] not in ([p] for p in dropped)]
                        data = ("\n".join(lines) + "\n").encode()
                    data = add_filesystem_config(data.decode(),
                                                 TRACE_FS_CONFIG + ARM_TRANSLATION_FS_CONFIG
                                                 + (ARM_TRANSLATION_DEFAULT_FS_CONFIG
                                                    if default_translator is not None else [])
                                                 + GAPPS_FS_CONFIG + ADDONS_FS_CONFIG + WIDEVINE_FS_CONFIG
                                                 + APP_MEMORY_FS_CONFIG
                                                 + (DXG_FS_CONFIG if dxg_payloads is not None else [])
                                                 + (["system/etc/init/dsa-su-guard.rc 0 0 644 capabilities=0x0",
                                                     "system/etc/init/dsa-keymint-key.rc 0 0 644 capabilities=0x0",
                                                     "system/etc/init/dsa-cacerts.rc 0 0 644 capabilities=0x0",
                                                     "system/xbin 0 2000 755 capabilities=0x0"]
                                                    if channeld_payload is not None else [])
                                                 + (["system/bin/su 0 0 755 capabilities=0x0"]
                                                    if su_payload is not None else [])
                                                 + added_fs_config.get(name, [])).encode()
                elif name == SYSTEM_EXT_FS_CONFIG and (agent_payload is not None or name in added_fs_config):
                    data = add_filesystem_config(data.decode(),
                                                 (AGENT_FS_CONFIG if agent_payload is not None else [])
                                                 + added_fs_config.get(name, [])).encode()
                elif name in added_fs_config:
                    data = add_filesystem_config(data.decode(), added_fs_config[name]).encode()
                elif name in FSTAB_DIRS.values():
                    text = data.decode()
                    for directory, config in FSTAB_DIRS.items():
                        if config == name:
                            # vendor/etc/... for the partition, first_stage_ramdisk/... for the ramdisk.
                            if name.startswith("META/vendor_boot"):
                                prefix = directory.split("RAMDISK/", 1)[1]
                            else:
                                prefix = directory.lower()
                            text += f"{prefix}fstab.dsa 0 0 644 capabilities=0x0\n"
                            text += f"{prefix}{DIRECT_MAPPED_FSTAB} 0 0 644 capabilities=0x0\n"
                    if name == "META/vendor_filesystem_config.txt":
                        text = update_vendor_filesystem_config(text, channeld_payload is not None, has_hwcomposer,
                                                               has_power, codec2=has_codec2, audio=has_audio, gnss=has_gnss, sensors=has_sensors, camera=has_camera, keymint=has_keymint, bluetooth=has_bluetooth)
                        if overlay_payload is not None:
                            text = add_filesystem_config(text, FRAMEWORK_OVERLAY_FS_CONFIG)
                        if settings_overlay_payload is not None:
                            text = add_filesystem_config(text, SETTINGS_OVERLAY_FS_CONFIG)
                        for overlay_name in design_payloads:
                            text = add_filesystem_config(text, overlay_fs_config(overlay_name))
                        if dxg_payloads is not None:
                            text = add_filesystem_config(text, dxg_vendor_fs_config(dxg_payloads)
                                                         + [DXG_UEVENTD_FS_CONFIG])
                        if otatools is not None and channeld_payload is not None:
                            text = add_filesystem_config(text, [DATA_TEMPLATE_FS_CONFIG])
                    data = text.encode()
                elif name == MISC_INFO and uncompressed_erofs:
                    data = uncompressed_erofs_misc_info(data.decode()).encode()
                elif name == PLAT_FILE_CONTEXTS:
                    text = with_zram_backing_context(data.decode())
                    if channeld_payload is not None:
                        text = update_plat_file_contexts(text)
                    data = text.encode()
                elif name in ("VENDOR/etc/selinux/vendor_file_contexts", "META/vendor_file_contexts"):
                    data = update_vendor_file_contexts(data.decode(), channeld_payload is not None,
                                                       has_hwcomposer, has_power, codec2=has_codec2,
                                                       audio=has_audio, gnss=has_gnss, sensors=has_sensors, camera=has_camera, keymint=has_keymint, bluetooth=has_bluetooth,
                                                       dxg=dxg_payloads).encode()
                    if widevine_hal:
                        data = with_widevine_file_contexts(data.decode()).encode()
                elif name == VENDOR_SERVICE_CONTEXTS:
                    if channeld_payload is not None or has_codec2 or has_camera:
                        data = update_vendor_service_contexts(
                            data.decode(), codec2=has_codec2, channeld=channeld_payload is not None,
                            camera=has_camera).encode()
                    # Whatever the vendor policy declares: a vendor built without Widevine
                    # labels no such service, and servicemanager would refuse the module's.
                    data = with_widevine_service_context(data.decode()).encode()
                elif has_audio and AUDIO_POLICY_CONFIG.match(name):
                    data = without_primary_audio_module(data.decode()).encode()
                elif name == VENDOR_PROPERTY_CONTEXTS:
                    data = update_vendor_property_contexts(data.decode()).encode()
            if name == INIT_RC:
                # The Widevine module's image, laid over /vendor/apex before apexd-bootstrap.
                data = with_widevine_early(data.decode()).encode()
            info.compress_type = zipfile.ZIP_STORED
            zout.writestr(info, data)
        zout.writestr(PREBUILT_OAT_RECORD, json.dumps(prebuilt, indent=2, sort_keys=True) + "\n")
        for directory in FSTAB_DIRS:
            zout.writestr(directory + "fstab.dsa", fstab)
            zout.writestr(directory + DIRECT_MAPPED_FSTAB, mapped_fstab)
        zout.writestr(MEMORY_RC, (HERE / "dsa-memory.rc").read_bytes())
        if data_template is not None:
            zout.writestr(DATA_TEMPLATE, data_template)
        zout.writestr(DISPLAY_RC, (HERE / "dsa-display.rc").read_bytes())
        zout.writestr(DISPLAY_SETTINGS, display_settings_xml())
        zout.writestr(TRACE_RC, (HERE / "dsa-trace.rc").read_bytes())
        zout.writestr(CONSOLE_RC, (HERE / "dsa-console.rc").read_bytes())
        zout.writestr(POWER_OFF_RC, (HERE / "dsa-power-off.rc").read_bytes())
        zout.writestr(ADB_RC, (HERE / "dsa-adb.rc").read_bytes())
        zout.writestr(ARM_TRANSLATION_RC, (HERE / "dsa-arm-translation.rc").read_bytes())
        for target, source_file in ARM_TRANSLATION_PROPS.items():
            zout.writestr(target, source_file.read_bytes())
        if default_translator is not None:
            zout.writestr(ARM_TRANSLATION_DEFAULT_IMAGE, default_translator)
            zout.writestr(ARM_TRANSLATION_DEFAULT_PROPS,
                          ARM_TRANSLATION_PROPS["SYSTEM/etc/dsa/arm-translation-on.prop"].read_bytes())
        if reach:
            for folder in ARM_TRANSLATION_FOLDERS:
                zout.writestr(directory_entry(folder + "/"), b"")
            for name in ARM_TRANSLATION_BOUND_FILES:
                zout.writestr(name, b"")
            for name, target in ARM_TRANSLATION_LINKS.items():
                zout.writestr(link_entry(name), target.encode())
        zout.writestr(GAPPS_RC, (HERE / "dsa-gapps.rc").read_bytes())
        zout.writestr(ADDONS_RC, (HERE / "dsa-addons.rc").read_bytes())
        zout.writestr(WIDEVINE_RC, (HERE / "dsa-widevine.rc").read_bytes())
        for target, source_file in GAPPS_PROPS.items():
            zout.writestr(target, source_file.read_bytes())
        zout.writestr(GAPPS_COMPILE_SCRIPT, (HERE / "gapps-compile.sh").read_bytes())
        zout.writestr(APP_MEMORY_RC, (HERE / "dsa-app-memory.rc").read_bytes())
        zout.writestr(APP_TRIM_SCRIPT, (HERE / "app-trim.sh").read_bytes())
        zout.writestr(APP_COMPILE_SCRIPT, (HERE / "app-compile.sh").read_bytes())
        for folder in added_gapps_folders:
            zout.writestr(directory_entry(folder + "/"), b"")
        if VENDOR_PROPERTY_CONTEXTS not in names:
            zout.writestr(VENDOR_PROPERTY_CONTEXTS, update_vendor_property_contexts(""))
        zout.writestr(UNAVAILABLE_FEATURES, unavailable_features(has_bluetooth))
        if has_hwcomposer:
            zout.writestr(HWCOMPOSER_BINARY, hwcomposer_payload)
            zout.writestr(HWCOMPOSER_RC, (HWCOMPOSER_DIR / "dsa-hwcomposer.rc").read_bytes())
            zout.writestr(HWCOMPOSER_MANIFEST, (HWCOMPOSER_DIR / "dsa-hwcomposer.xml").read_bytes())
        if has_power:
            for name, payload in power_payloads.items():
                zout.writestr(name, payload)
        if channeld_payload is not None:
            zout.writestr(CHANNELD_BINARY, channeld_payload)
            zout.writestr(CHANNELD_RC, (HERE / "dsa-channeld.rc").read_bytes())
            zout.writestr(SU_GUARD_RC, (HERE / "dsa-su-guard.rc").read_bytes())
            zout.writestr(KEYMINT_KEY_RC, (HERE / "dsa-keymint-key.rc").read_bytes())
            zout.writestr(CACERTS_RC, (HERE / "dsa-cacerts.rc").read_bytes())
            zout.writestr(CHANNEL_MANIFEST, (HERE / "dsa-channel-manifest.xml").read_bytes())
        if su_payload is not None:
            zout.writestr(SU_CLIENT_BINARY, su_payload)
        if has_codec2:
            for name, payload in codec2_payloads.items():
                zout.writestr(name, payload)
        if has_audio:
            zout.writestr(AUDIO_BINARY, audio_payload)
            zout.writestr(AUDIO_RC, (AUDIO_DIR / "dsa-audio.rc").read_bytes())
        if has_gnss:
            for name, payload in gnss_payloads.items():
                zout.writestr(name, payload)
        if has_bluetooth:
            for name, payload in bluetooth_payloads.items():
                zout.writestr(name, payload)
        if has_sensors:
            for name, payload in sensors_payloads.items():
                zout.writestr(name, payload)
        if has_camera:
            for name, payload in camera_payloads.items():
                zout.writestr(name, payload)
        if dxg_payloads is not None:
            for name, payload in dxg_payloads.items():
                zout.writestr(name, payload)
            for target, source_file in DXG_PROPS.items():
                zout.writestr(target, source_file.read_bytes())
            if DXG_UEVENTD not in names:
                zout.writestr(DXG_UEVENTD, add_dxg_ueventd_rule(""))
        if has_keymint:
            # The files the build has under the same name (libssl, should a build carry it) were
            # replaced above; the rest are added.
            for name in KEYMINT_FILES:
                if name not in replaced_framework:
                    zout.writestr(name, framework[name])
                    replaced_framework.add(name)
            zout.writestr(KEYMINT_RC, KEYMINT_RC_SOURCE.read_bytes())
        if VENDOR_SERVICE_CONTEXTS not in names:
            contexts = update_vendor_service_contexts(
                "", codec2=has_codec2, channeld=channeld_payload is not None, camera=has_camera)
            contexts = with_widevine_service_context(contexts)
            zout.writestr(VENDOR_SERVICE_CONTEXTS, contexts)
        if overlay_payload is not None:
            zout.writestr(FRAMEWORK_OVERLAY_APK, overlay_payload)
        if settings_overlay_payload is not None:
            zout.writestr(SETTINGS_OVERLAY_APK, settings_overlay_payload)
        for overlay_name, payload in design_payloads.items():
            zout.writestr(f"VENDOR/overlay/{overlay_name}", payload)
        if default_apps_payloads is not None:
            # What is left was not in the build (DocumentsUI was written in its place above).
            for path, payload in default_apps_payloads.items():
                print(f"adding the default app {path}", flush=True)
                zout.writestr(path, payload)
            zout.writestr(DEFAULT_APPS_SYSCONFIG, default_apps_sysconfig(default_apps_in_image))
            zout.writestr(DEFAULT_APPS_PERMISSIONS, default_apps_permissions(default_apps_in_image))
        if agent_payload is not None:
            zout.writestr(AGENT_APK, agent_payload)
            zout.writestr(AGENT_PERMISSIONS, AGENT_PERMISSIONS_SOURCE.read_bytes())
            zout.writestr(AGENT_DEFAULT_PERMISSIONS, AGENT_DEFAULT_PERMISSIONS_SOURCE.read_bytes())
            zout.writestr(AGENT_SYSCONFIG, AGENT_SYSCONFIG_SOURCE.read_bytes())
        if vulkan_payload is not None and not replaced_vulkan_payload:
            zout.writestr(VULKAN_RANCHU_LIBRARY, vulkan_payload)
            replaced_vulkan_payload = True
        if "VENDOR/etc/selinux/vendor_file_contexts" not in names:
            contexts = update_vendor_file_contexts("", channeld_payload is not None, has_hwcomposer, has_power,
                                                   codec2=has_codec2, audio=has_audio, gnss=has_gnss, sensors=has_sensors, camera=has_camera, keymint=has_keymint, bluetooth=has_bluetooth,
                                                   dxg=dxg_payloads)
            if widevine_hal:
                contexts = with_widevine_file_contexts(contexts)
            zout.writestr("VENDOR/etc/selinux/vendor_file_contexts", contexts.encode())
    if graphics_payload is not None and not replaced_graphics_payload:
        dest.unlink(missing_ok=True)
        raise ValueError(f"target_files does not contain {GFXSTREAM_LIBRARY}")
    if framework is not None and set(framework) - replaced_framework:
        dest.unlink(missing_ok=True)
        raise ValueError("target_files does not contain "
                         + ", ".join(sorted(set(framework) - replaced_framework))
                         + ", which the patched framework replaces")


# image.json's signature, beside it: PKCS #1 v1.5 with SHA-256 by the verified boot key, the AVB
# key that signs the vbmeta images. The host is the guest's bootloader and checks it with DSA's AVB
# public key before every boot, so the kernel, initrd and system disk hashes and the kernel command
# line image.json records are as trusted as the vbmeta images. sign-image.sh makes it; whatever
# changes image.json afterwards (dsa-release direct-mapped records the system disk's hashes in it)
# runs it again.
MANIFEST_SIGNATURE = "image.json.sig"
SIGN_IMAGE = HERE / "sign-image.sh"


def sign_manifest(folder, keys):
    """Signs the image.json in `folder` with the verified boot key in the key set `keys`."""
    run("bash", SIGN_IMAGE, folder, keys)


def manifest_signature_problems(folder, keys):
    """The problems with the signature of the image.json in `folder`: it must be there, and be the
    signature of the verified boot key in the key set `keys`."""
    signature = Path(folder) / MANIFEST_SIGNATURE
    if not signature.exists():
        return [f"the image has no {MANIFEST_SIGNATURE}, so the host would boot it unverified"]
    result = subprocess.run(["openssl", "dgst", "-sha256", "-prverify", str(Path(keys) / "avb.pem"),
                             "-signature", str(signature), str(Path(folder) / "image.json")],
                            capture_output=True, text=True)
    if result.returncode != 0:
        return [f"{MANIFEST_SIGNATURE} is not the verified boot key's signature of image.json, so the "
                f"host would refuse to boot the image ({(result.stdout + result.stderr).strip()})"]
    return []


def key_arguments(target_files, keys):
    """The sign_target_files_apks options that put every certificate and key on ours."""
    args = ["-d", keys]
    with zipfile.ZipFile(target_files) as z:
        certs = set()
        for line in z.read("META/apkcerts.txt").decode().splitlines():
            m = re.search(r'certificate="([^"]+)"', line)
            if m and m.group(1) not in ("PRESIGNED", ""):
                certs.add(m.group(1))
        apexes = z.read("META/apexkeys.txt").decode().splitlines()
    standard = {"testkey", "platform", "shared", "media", "networkstack", "sdk_sandbox"}
    for cert in sorted(certs):
        base = cert[: -len(".x509.pem")]
        stem = os.path.basename(base)
        if base.startswith("build/make/target/product/security/") and stem in standard:
            continue
        own = {"com.android.bluetooth": "bluetooth", "nfc": "nfc"}.get(stem, "releasekey")
        args += ["-k", f"{base}={keys}/{own}"]
    for line in apexes:
        fields = dict(re.findall(r'(\w+)="([^"]*)"', line))
        if not fields or fields.get("private_key") == "PRESIGNED":
            continue
        # APEX containers are signed by file name (-e); the payload has its own key.
        args += ["-e", f"{fields['name']}={keys}/apexcontainer"]
        args += ["--extra_apex_payload_key", f"{fields['name']}={keys}/apex.pem"]
    avb = f"{keys}/avb.pem"
    for part in ["vbmeta", "vbmeta_system", "vbmeta_vendor", "boot", "init_boot"]:
        args += [f"--avb_{part}_key", avb, f"--avb_{part}_algorithm", "SHA256_RSA4096"]
    for part in ["vendor_boot", "vbmeta_system_dlkm", "vbmeta_vendor_dlkm"]:
        args += ["--avb_extra_custom_image_key", f"{part}={avb}"]
        args += ["--avb_extra_custom_image_algorithm", f"{part}=SHA256_RSA4096"]
    return args


def extract_tree(z, prefix, dest):
    """Writes the entries under prefix to dest as the tree they describe.

    zipfile.extract would turn symbolic links into files holding their target, and the
    ramdisk would lose its empty directories (proc, sys, dev...), which first stage init
    mounts onto: without them it stops and the kernel panics.
    """
    shutil.rmtree(dest, ignore_errors=True)
    dest.mkdir(parents=True)
    for info in z.infolist():
        if not info.filename.startswith(prefix) or info.filename == prefix:
            continue
        path = dest / info.filename[len(prefix):]
        mode = info.external_attr >> 16
        if info.filename.endswith("/"):
            path.mkdir(parents=True, exist_ok=True)
        elif stat.S_ISLNK(mode):
            path.parent.mkdir(parents=True, exist_ok=True)
            os.symlink(z.read(info).decode(), path)
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(z.read(info))


# The system apps users open, compiled to machine code when the image is made. The build
# compiles them only into system_other, which the guest does not have, and only with the
# verify filter. On first boot ART verifies them too and nothing more, so they run
# interpreted and through the JIT, and each screen of Settings took 100 to 350 ms to open.
# Settings' dex is edited above, so no published odex could match it anyway. Each app is
# compiled with speed-profile when it carries a profile (assets/dexopt/baseline.prof), and
# with speed otherwise; Settings always with speed. The odex goes next to the APK, where ART
# takes it as the factory build's (compilation reason prebuilt), so first boot has nothing
# left to compile for these apps. Apps the image lacks are skipped.
# PermissionController is not here: it lives inside the permission APEX, which is signed
# and read-only, and ART takes no odex beside an APK inside an APEX.
SETTINGS_APP = "SYSTEM_EXT/priv-app/Settings/Settings.apk"
COMPILED_APPS = [
    SETTINGS_APP,
    "SYSTEM/priv-app/DocumentsUI/DocumentsUI.apk",
    "SYSTEM/priv-app/PackageInstaller/PackageInstaller.apk",
    "SYSTEM/priv-app/IntentResolver/IntentResolver.apk",
    "SYSTEM/priv-app/SoundPicker/SoundPicker.apk",
    "SYSTEM/app/PrintSpooler/PrintSpooler.apk",
    "SYSTEM_EXT/priv-app/StorageManager/StorageManager.apk",
    "PRODUCT/app/webview/webview.apk",
    AGENT_APK,
]
# The default apps are apps users open too (DocumentsUI is above already).
COMPILED_APPS += [app["image"] for app in default_apps() if app["image"] not in COMPILED_APPS]
# The apps whose dex make-image.py edits (edit_settings_apk), compiled after the edits with
# the rest. dex2oat verifies every method as it compiles, and refuses an edited app with a
# method the verifier rejects outright: ART would throw a VerifyError instead of running it,
# and the app would close the moment that class loads.
EDITED_APPS = [SETTINGS_APP]
# What differs between the guest architectures DSA makes images for: the kernel's file
# format and name, ART's instruction set and its variant, and the ELF machine number of a
# binary built for the guest. arm64 is 64-bit only: the guest runs no 32-bit ARM code.
ARCHES = {
    "x86_64": {"kernel": "bzImage", "isa": "x86_64", "isa_variant": "x86_64", "elf_machine": 62},
    "arm64": {"kernel": "Image", "isa": "arm64", "isa_variant": "generic", "elf_machine": 183},
}
DEFAULT_ARCH = "x86_64"
# The binaries DSA builds for the guest, where the image keeps them.
DSA_GUEST_BINARIES = [
    SU_CLIENT_BINARY,
    "VENDOR/bin/dsa-channeld",
    "VENDOR/bin/hw/dsa-hwcomposer",
    "VENDOR/bin/hw/dsa-codec2",
    "VENDOR/bin/hw/dsa-power",
    "VENDOR/bin/hw/dsa-health",
    "VENDOR/lib64/hw/vulkan.ranchu.so",
    "VENDOR/lib64/libOpenglSystemCommon.so",
]
COMPILED_ISA = ARCHES[DEFAULT_ARCH]["isa"]
COMPILED_ISA_VARIANT = ARCHES[DEFAULT_ARCH]["isa_variant"]
CAPEX_ORIGINAL = "original_apex"
EMBEDDED_PROFILE = "assets/dexopt/baseline.prof"
# Where an app's shared libraries are listed when the build left no odex to read them from:
# the agent declares none.
DEFAULT_CLASS_LOADER_CONTEXT = "PCL[]"
# Compiled against the same boot image as the framework's own odex files.
FRAMEWORK_ODEX = f"SYSTEM/framework/oat/{COMPILED_ISA}/services.odex"


def use_arch(arch):
    """Aims the app compilation and its checks at `arch`'s boot image, and names the device
    after it: dsa_x86_64 or dsa_arm64."""
    global COMPILED_ISA, COMPILED_ISA_VARIANT, FRAMEWORK_ODEX
    if arch not in ARCHES:
        raise ValueError(f"the guest architecture must be one of {', '.join(ARCHES)}, not {arch}")
    COMPILED_ISA = ARCHES[arch]["isa"]
    COMPILED_ISA_VARIANT = ARCHES[arch]["isa_variant"]
    FRAMEWORK_ODEX = f"SYSTEM/framework/oat/{COMPILED_ISA}/services.odex"
    IDENTITY["device"] = IDENTITY["name"] = identity_device(arch)


def identity_device(arch):
    """The device and product name of an image for `arch`."""
    return f"dsa_{arch}"


def image_spec(images, major, arch=DEFAULT_ARCH):
    """The inputs.json entry for Android `major` on `arch`. An entry without an arch is x86_64."""
    for spec in images:
        if spec["android_major"] == major and spec.get("arch", DEFAULT_ARCH) == arch:
            return spec
    raise ValueError(f"inputs.json has no image for Android {major} on {arch}")


# An image's build number (image.json "build") is its AOSP build number times 100 plus its
# revision, so a host orders two images of one build by revision, and any image of a newer
# build after them. A revision of 100 would read as the next build.
MAX_REVISION = 99


# DSA's revision of an image says the release channel it was made for:
#   stable        -<n>              17.0.0-16373615-15
#   pre-release   -<n>.<m>          17.0.0-16373615-15.1, made on the stable -15 and before -16
#   development   -<n>.<m>-dev.<k>  17.0.0-16373615-15.1-dev.12, never published
# The host orders them -15 < -15.1-dev.k < -15.1 < -15.2 < -16. The build number carries n
# alone, so a host that does not know -<n>.<m> never takes a pre-release over its stable -<n>.
CHANNELS = ("stable", "prerelease", "development")


def revision_label(spec):
    """The revision as the version writes it: "15" or "15.1"."""
    return str(spec.get("revision_label", spec.get("revision", 1)))


def version_parts(spec):
    """What comes before and after the revision in `spec`'s version: ("17.0.0", "-arm64") for
    "17.0.0-16373615-9-arm64"."""
    marker = f"-{spec['build_id']}-{revision_label(spec)}"
    version = spec["version"]
    at = version.find(marker)
    rest = version[at + len(marker):] if at >= 0 else None
    if rest is None or not (rest == "" or rest.startswith("-")):
        raise ValueError(f"version {version} does not name build {spec['build_id']} "
                         f"revision {revision_label(spec)}")
    return version[:at], rest


def parse_revision(revision):
    """(n, m) of a revision: 15 or "15" is (15, 0), "15.1" is (15, 1)."""
    text = str(revision)
    match = re.fullmatch(r"([0-9]+)(?:\.([0-9]+))?", text)
    if isinstance(revision, bool) or not match:
        raise ValueError(f"a revision is <n> or <n>.<m> in whole numbers, not {revision!r}")
    n, m = int(match.group(1)), int(match.group(2) or 0)
    if match.group(2) is not None and m < 1:
        raise ValueError(f"a pre-release revision <n>.<m> has m from 1, not {revision!r}")
    return n, m


def version_of(spec, revision):
    """The version that names the image of the inputs.json entry `spec` at `revision` (<n> or
    <n>.<m>): "17.0.0-16373615-10" for "17.0.0-16373615-9" at 10, "17.0.0-16373615-10.1" at
    "10.1", "17.0.0-16373615-10-arm64" for an arm64 one."""
    head, rest = version_parts(spec)
    return f"{head}-{spec['build_id']}-{revision}{rest}"


def revised(spec, revision):
    """The inputs.json entry `spec` as the image of `revision` (<n>, or <n>.<m> for a
    pre-release), with the version that names it. The build number takes <n>."""
    n, m = parse_revision(revision)
    if not 1 <= n <= MAX_REVISION:
        raise ValueError(f"revision {revision} is outside 1 to {MAX_REVISION}: the image's build "
                         f"number is the AOSP build times 100 plus the revision")
    if n < spec.get("revision", 1):
        raise ValueError(f"revision {revision} is lower than inputs.json's {spec.get('revision', 1)}")
    label = f"{n}.{m}" if m else str(n)
    return dict(spec, revision=n, revision_label=label, version=version_of(spec, label))


def as_development_build(spec, number):
    """The inputs.json entry `spec` as development build `number`: -dev.<number> follows its
    revision (-<n>.<m>-dev.<number>), and its build number stays the revision's. The
    Development build workflow makes such an image for testing on one computer and never
    publishes it; the host orders it after the release before it and before the release of its
    own revision, and a newer development build of the same revision after an older one."""
    if not isinstance(number, int) or isinstance(number, bool) or number < 1:
        raise ValueError(f"a development build number is a whole number from 1, not {number!r}")
    head, rest = version_parts(spec)
    return dict(spec, version=f"{head}-{spec['build_id']}-{revision_label(spec)}-dev.{number}{rest}")


def published_revisions(spec, tags):
    """(n, m) of every image of `spec`'s build and architecture that the release tags name; m
    is 0 for a stable image."""
    head, rest = version_parts(spec)
    pattern = re.compile(rf"android-{re.escape(head)}-{re.escape(str(spec['build_id']))}"
                         rf"-([0-9]+)(?:\.([0-9]+))?{re.escape(rest)}")
    found = []
    for tag in tags:
        match = pattern.fullmatch(tag.strip())
        if match:
            found.append((int(match.group(1)), int(match.group(2) or 0)))
    return found


def next_revision(spec, tags):
    """The revision a new stable image of `spec` gets, given the release tags already
    published: one past the highest n published for the same build and architecture (stable or
    pre-release), and never below inputs.json's revision. A published image is never replaced:
    a host that has it would not see the new one as an update, and installs that checked its
    hashes would fail."""
    highest = max((n for n, _ in published_revisions(spec, tags)), default=0)
    revision = max(spec.get("revision", 1), highest + 1)
    if revision > MAX_REVISION:
        raise ValueError(f"build {spec['build_id']} has used every revision up to {MAX_REVISION}; "
                         f"move inputs.json to a newer AOSP build")
    return revision


def next_revision_label(spec, tags, channel):
    """The revision a new image of `spec` on `channel` gets, as the version writes it. Stable:
    next_revision, "16" after -15 and -15.2. Pre-release: <n>.<m> on the newest n published
    (never below inputs.json's revision), one past its highest m, "15.3" after -15.2. A
    development build takes the next pre-release's revision, and the Development build adds
    -dev.<run number> after it."""
    if channel not in CHANNELS:
        raise ValueError(f"the channel is one of {', '.join(CHANNELS)}, not {channel}")
    if channel == "stable":
        return str(next_revision(spec, tags))
    published = published_revisions(spec, tags)
    n = max([spec.get("revision", 1)] + [pn for pn, _ in published])
    if n > MAX_REVISION:
        raise ValueError(f"build {spec['build_id']} has used every revision up to {MAX_REVISION}; "
                         f"move inputs.json to a newer AOSP build")
    m = max((pm for pn, pm in published if pn == n), default=0) + 1
    return f"{n}.{m}"


def kernel_name(arch):
    """The file name the guest kernel has in an image: bzImage on x86_64, Image on arm64."""
    return ARCHES[arch]["kernel"]


def kernel_format(data):
    """The architecture a kernel file boots on, read from its header: x86_64 for a bzImage
    (its setup header says HdrS at 0x202), arm64 for an arm64 Image (ARM\\x64 at 0x38), and
    None for anything else."""
    if len(data) >= 0x206 and data[0x202:0x206] == b"HdrS":
        return "x86_64"
    if len(data) >= 0x3c and data[0x38:0x3c] == b"ARM\x64":
        return "arm64"
    return None


def elf_machine(data):
    """The e_machine of a little-endian 64-bit ELF file, or None for anything else."""
    if len(data) < 20 or data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
        return None
    return int.from_bytes(data[18:20], "little")
PARTITION_DIRS = {"SYSTEM": "system", "SYSTEM_EXT": "system_ext", "PRODUCT": "product",
                  "VENDOR": "vendor", "ODM": "odm"}
PARTITION_FS_CONFIG = {
    "SYSTEM": "META/filesystem_config.txt",
    "SYSTEM_EXT": "META/system_ext_filesystem_config.txt",
    "PRODUCT": "META/product_filesystem_config.txt",
}
OAT_KEYS = ["bootclasspath", "bootclasspath-checksums", "classpath", "compilation-reason",
            "compiler-filter"]


def oat_key_values(odex):
    """The key-value store of an odex's oat header: the filter, the boot class path and its
    checksums, and the class loader context (classpath) it was compiled for."""
    start = odex.find(b"oat\n")
    if start < 0:
        raise ValueError("not an oat file")
    header = odex[start:start + (1 << 20)]
    values = {}
    for key in OAT_KEYS:
        at = header.find(b"\0" + key.encode() + b"\0")
        if at < 0:
            continue
        at += len(key) + 2
        values[key] = header[at:header.index(b"\0", at)].decode()
    return values


def vdex_checksums(vdex):
    """The dex checksums a vdex was made for: the CRC-32 of each classes*.dex in the APK."""
    if vdex[:4] != b"vdex":
        raise ValueError("not a vdex file")
    (sections,) = struct.unpack_from("<I", vdex, 8)
    for i in range(sections):
        kind, offset, size = struct.unpack_from("<III", vdex, 12 + 12 * i)
        if kind == 0:
            return list(struct.unpack_from(f"<{size // 4}I", vdex, offset))
    raise ValueError("the vdex has no checksum section")


def apk_dex_checksums(apk):
    """The CRC-32 of each classes*.dex in an APK, in the order ART reads them."""
    with zipfile.ZipFile(io.BytesIO(apk)) as z:
        dexes = {i.filename: i.CRC for i in z.infolist() if re.fullmatch(r"classes\d*\.dex", i.filename)}
    order = sorted(dexes, key=lambda n: int(n[len("classes"):-len(".dex")] or 1))
    return [dexes[n] for n in order]


def device_path(name):
    """/system_ext/priv-app/... for SYSTEM_EXT/priv-app/..."""
    partition, rest = name.split("/", 1)
    return f"/{PARTITION_DIRS[partition]}/{rest}"


def oat_files(apk):
    """The odex and vdex target_files members ART looks for beside an APK or a jar."""
    folder, file = apk.rsplit("/", 1)
    stem = file.rsplit(".", 1)[0]
    return (f"{folder}/oat/{COMPILED_ISA}/{stem}.odex", f"{folder}/oat/{COMPILED_ISA}/{stem}.vdex")


def factory_odex(apk):
    """Where the build put the app's own (verify only) odex: in system_other."""
    odex, _ = oat_files(apk)
    return "SYSTEM_OTHER" + device_path(odex)


def oat_filesystem_config(apk):
    """The filesystem configuration member and the rules for an APK's oat folder and files."""
    partition = apk.split("/", 1)[0]
    folder = device_path(apk).rsplit("/", 1)[0].lstrip("/")
    odex, vdex = (device_path(n).lstrip("/") for n in oat_files(apk))
    return PARTITION_FS_CONFIG[partition], [
        f"{folder}/oat 0 0 755 capabilities=0x0",
        f"{folder}/oat/{COMPILED_ISA} 0 0 755 capabilities=0x0",
        f"{odex} 0 0 644 capabilities=0x0",
        f"{vdex} 0 0 644 capabilities=0x0",
    ]


def compiler_filter(apk, has_profile):
    """speed for Settings, speed-profile for an app that carries a profile, speed otherwise."""
    if apk == SETTINGS_APP:
        return "speed"
    return "speed-profile" if has_profile else "speed"


def class_loader_contexts(context, root):
    """The class loader context dex2oat opens (each library at its copy under root) and the
    one it stores (the device's paths). The checksums of the published odex are dropped:
    dex2oat records the ones of the files it opens."""
    stored = re.sub(r"\*\d+", "", context)
    host = re.sub(r"(?<=[\[:#])(/[^\]:#*]+)", lambda m: str(root) + m.group(1), stored)
    return host, stored


def boot_image_locations(bootclasspath, checksums):
    """The device's boot image, as dex2oat names it: the primary image and each extension,
    one per "i;<count>/<checksum>" in the framework odex's bootclasspath-checksums."""
    jars = bootclasspath.split(":")
    locations, first = [], 0
    for part in checksums.split(":"):
        m = re.fullmatch(r"i;(\d+)/[0-9a-f]+", part)
        if not m:
            break
        name = "boot.art" if first == 0 else f"boot-{Path(jars[first]).stem}.art"
        locations.append(f"/system/framework/{name}")
        first += int(m.group(1))
    if not locations:
        raise ValueError(f"no boot image in the checksums {checksums!r}")
    return locations


def apex_jar_sources(bootclasspath, names):
    """The APEX files (target_files members) that hold the boot class path's /apex jars."""
    sources = {}
    for jar in bootclasspath.split(":"):
        if not jar.startswith("/apex/"):
            continue
        apex = jar.split("/")[2]
        found = [f"{p}/apex/{apex}{ext}" for p in PARTITION_DIRS for ext in (".apex", ".capex")
                 if f"{p}/apex/{apex}{ext}" in names]
        if not found:
            raise ValueError(f"the boot class path needs {jar}, but no partition has the {apex} APEX")
        sources[apex] = found[0]
    return sources


def dex2oat_command(dex2oat, apk, dex_location, odex, root, bootclasspath, boot_images, contexts,
                    filter, profile=None, extra=(), app_image=None, oat_location=None):
    """The dex2oat command line the build itself uses to compile a system app, aimed at the
    guest's boot image (COMPILED_ISA), with an app image (.art) at `app_image` when given. The
    odex is named as beside the APK or jar unless `oat_location` says where the device has it
    (a system server jar of an APEX has its odex in /system/framework/oat)."""
    host_context, stored_context = contexts
    jars = bootclasspath.split(":")
    if oat_location is None:
        oat_location = f"{dex_location.rsplit('/', 1)[0]}/oat/{COMPILED_ISA}/{Path(odex).name}"
    cmd = [
        dex2oat, "--avoid-storing-invocation",
        # The build's own heap size: the heap must fit in the low 4 GiB, and 2 GiB did not.
        "--runtime-arg", "-Xms64m", "--runtime-arg", "-Xmx512m",
        "--runtime-arg", "-Xbootclasspath:" + ":".join(f"{root}{j}" for j in jars),
        "--runtime-arg", "-Xbootclasspath-locations:" + bootclasspath,
        f"--class-loader-context={host_context}",
        f"--stored-class-loader-context={stored_context}",
        "--boot-image=" + ":".join(f"{root}{i}" for i in boot_images),
        f"--dex-file={apk}", f"--dex-location={dex_location}",
        f"--oat-file={odex}", f"--oat-location={oat_location}",
        f"--android-root={root}/empty",
        f"--instruction-set={COMPILED_ISA}", f"--instruction-set-variant={COMPILED_ISA_VARIANT}",
        "--instruction-set-features=default",
        "--no-generate-debug-info", "--generate-build-id", "--force-determinism",
        "--no-inline-from=core-oj.jar",
        f"--compiler-filter={filter}", "--compilation-reason=prebuilt",
        *extra,
    ]
    if profile is not None:
        cmd += [f"--profile-file={profile}", "--resolve-startup-const-strings=true"]
    if app_image is not None:
        cmd += [f"--app-image-file={app_image}", "--image-format=lz4"]
    return cmd


# framework.jar from the Framework build (framework_lock.FRAMEWORK_JAR), built from the published
# build's source with DSA's change that rebuilds the views of a task set to forced system scaling
# at its new density. It is on the boot class path, and its code is in the primary boot image
# (boot.art, .oat and .vdex and one more of each per jar: the ART module's jars, framework.jar and
# the other framework jars, compiled together). ART throws a boot image away whole when one of its
# jars is not the dex it was compiled from, and every process then runs the framework from its
# dex, interpreted, with the framework's classes in its own memory. So when a jar of the system
# partition on the boot class path differs from the one the published boot image was compiled from
# (stale_boot_jars), the image compiles the boot images again (rebuild_boot_images) as the build
# compiles them (build/soong's java/dexpreopt_bootjars.go): the primary image, then each extension
# (the mainline one, boot-framework-adservices.art) against it, with the published build's
# profiles, dirty image objects, preloaded classes, filters and base address. Every odex names the
# checksums of the boot images it was compiled against, so every odex the image ships is then
# compiled again too: the system server's and the other framework jars' (boot_image_jar_jobs) and
# every app the published build compiled (compile_jobs). boot_image_problems checks the result.
#
# ART finds the boot images by name, not by looking at what is in the folder: the primary image is
# boot.art, and the image that holds the boot class path's jar <jar> (an extension, or a later
# component of a multi-image) is boot-<jar>.art. The runtime adds the mainline extension as
# boot-<first mainline jar>.art. dex2oat names its output the same way from the --image it is
# given (ImageSpace::ExpandMultiImageLocations), so the build gives it boot.art for every image,
# the extensions too, and dex2oat makes boot-framework-adservices.art of it. An extension given
# boot-framework-adservices.art itself comes out as boot-framework-adservices-framework-adservices
# .art, which nothing loads, while the published extension stays where ART looks.
BOOT_IMAGE_PROFILE = "SYSTEM/etc/boot-image.prof"
BOOT_IMAGE_DIRTY_OBJECTS = "SYSTEM/etc/dirty-image-objects"
BOOT_IMAGE_PRELOADED_CLASSES = "SYSTEM/etc/preloaded-classes"
# The boot image profile an APEX of the boot class path carries for its own jars (the ART module's).
APEX_BOOT_IMAGE_PROFILE = "etc/boot-image.prof"
# The partitions whose framework jars have their odex in framework/oat/<isa>/.
FRAMEWORK_OAT_PARTITIONS = ("SYSTEM", "SYSTEM_EXT", "PRODUCT", "VENDOR", "ODM")
# The instruction sets a build may have boot images for, each in SYSTEM/framework/<isa>/.
BOOT_IMAGE_ISAS = ("arm", "arm64", "x86", "x86_64", "riscv64")
BOOT_IMAGE_SUFFIXES = (".art", ".oat", ".vdex")


def art_header(data):
    """The fields of a boot image (.art) header that say which image it is: its component count
    (0 for a later component of a multi-image), the address it is mapped at, its reservation size,
    its checksum, and the same of the images it extends (0 for a primary image): their address,
    the size they reserve together, their component count and their checksums XORed together."""
    if data[:4] != b"art\n":
        raise ValueError("not an ART image")
    fields = struct.unpack_from("<14I", data, 8)
    return {"reservation": fields[0], "components": fields[1], "begin": fields[2], "checksum": fields[4],
            "boot_begin": fields[10], "boot_size": fields[11], "boot_components": fields[12],
            "boot_checksum": fields[13]}


def boot_image_stem(index, jars):
    """The name ART gives the boot image files of the boot class path's `index`th jar: boot for
    the first jar, boot-<jar> for every other, whether it starts an extension or is a later
    component of a multi-image."""
    return "boot" if index == 0 else f"boot-{Path(jars[index]).stem}"


def boot_image_chunks(names, read, bootclasspath):
    """The guest's boot images, as ART finds them: [(art member, header)], the primary image
    (boot.art) first, then each extension, the image named after the first jar no image before it
    holds (boot_image_stem). Each header also says the index of its first jar (start). A
    multi-image's later components (boot-framework.art) are part of the image before them, not
    images of their own, and a boot image file under any other name is not loaded at all."""
    folder = f"SYSTEM/framework/{COMPILED_ISA}/"
    jars = bootclasspath.split(":")
    chunks, index = [], 0
    while index < len(jars):
        member = f"{folder}{boot_image_stem(index, jars)}.art"
        header = art_header(read(member)) if member in names else None
        if header is not None and header["components"] and (index == 0) == (header["boot_components"] == 0):
            chunks.append((member, dict(header, start=index)))
            index += header["components"]
        elif index == 0:
            return []
        else:
            index += 1
    return chunks


def boot_image_component_stems(names, header, jars):
    """The names of the files of the boot image `header` describes (see boot_image_chunks): one
    per jar for a multi-image, the first jar's alone for an image compiled as a single image."""
    start, count = header["start"], header["components"]
    later = [boot_image_stem(i, jars) for i in range(start + 1, min(start + count, len(jars)))]
    folder = f"SYSTEM/framework/{COMPILED_ISA}/"
    if later and not any(f"{folder}{stem}.art" in names for stem in later):
        return [boot_image_stem(start, jars)]
    return [boot_image_stem(start, jars)] + later


def boot_image_vdex_member(names, stem):
    """Where the system partition keeps a boot image's vdex: beside the images' folder, which
    links to it, or in the images' folder when only that has it."""
    shared, own = f"SYSTEM/framework/{stem}.vdex", f"SYSTEM/framework/{COMPILED_ISA}/{stem}.vdex"
    return own if own in names and shared not in names else shared


def boot_image_files(names, read, bootclasspath):
    """Every member of the guest's boot image chain: the .art, .oat and .vdex of each component of
    each image, and the links the images' folder has to the vdex files beside it."""
    jars = bootclasspath.split(":")
    files = set()
    for _, header in boot_image_chunks(names, read, bootclasspath):
        for stem in boot_image_component_stems(names, header, jars):
            folder = f"SYSTEM/framework/{COMPILED_ISA}/{stem}"
            files |= {folder + ".art", folder + ".oat", folder + ".vdex", boot_image_vdex_member(names, stem)}
    return files


def boot_image_leftovers(names, read, bootclasspath):
    """The boot image files of the guest's instruction set that are no part of its boot image
    chain (boot_image_files): ART never loads them, and an image compiled under another name
    leaves the one ART loads as it was."""
    expected = boot_image_files(names, read, bootclasspath)
    folder = f"SYSTEM/framework/{COMPILED_ISA}/"
    found = {name for name in names
             if Path(name).name.startswith("boot") and Path(name).suffix in BOOT_IMAGE_SUFFIXES
             and (name.startswith(folder) and "/" not in name[len(folder):]
                  or name.startswith("SYSTEM/framework/") and name.count("/") == 2
                  and name.endswith(".vdex"))}
    return sorted(found - expected)


def other_isa_boot_images(names):
    """The boot image files of the instruction sets the guest does not run, which compiling the
    guest's boot images again would leave pointing at the vdex files it replaced."""
    return sorted(name for name in names
                  for isa in BOOT_IMAGE_ISAS if isa != COMPILED_ISA
                  if name.startswith(f"SYSTEM/framework/{isa}/boot")
                  and Path(name).suffix in BOOT_IMAGE_SUFFIXES)


def boot_image_checksums(names, read, bootclasspath):
    """What an odex compiled against the guest's boot images records of them at the start of its
    bootclasspath-checksums: i;<component count>/<checksum> for each image, as dex2oat writes it."""
    return ":".join(f"i;{header['components']}/{header['checksum']:08x}"
                    for _, header in boot_image_chunks(names, read, bootclasspath))


def boot_image_locations_of(chunks):
    """The --boot-image locations of the boot images boot_image_chunks found."""
    return [f"/system/framework/{Path(member).name}" for member, _ in chunks]


def extended_images(chunks, header):
    """What an image (an extension or an app image) whose header is `header` must say of the boot
    images it extends, from the guest's boot images `chunks`: the component count, XORed checksum
    and reservation size of the images it covers, which ART counts from the primary image on and
    which must end where an image ends. None when its count ends inside an image."""
    count = checksum = size = 0
    for _, before in chunks:
        if count == header["boot_components"]:
            break
        count += before["components"]
        checksum ^= before["checksum"]
        size += before["reservation"]
    if count != header["boot_components"]:
        return None
    return {"boot_components": count, "boot_checksum": checksum, "boot_size": size}


def extends_guest_images(chunks, header):
    """Whether an image with `header` extends a prefix of the guest's boot images `chunks` as
    ART checks it (BootImageLayout::ValidateBootImageChecksum)."""
    expected = extended_images(chunks, header)
    return expected is not None and all(header[key] == value for key, value in expected.items())


def boot_image_chain_problems(names, read, bootclasspath):
    """What is wrong with the guest's boot image chain itself: an image that does not start where
    the one before it ends or holds more jars than the boot class path has left, an extension
    whose header does not name the images before it as ART counts them, a file of an image
    missing, and a boot image file no image is (boot_image_leftovers)."""
    jars = bootclasspath.split(":")
    chunks = boot_image_chunks(names, read, bootclasspath)
    problems, covered = [], 0
    for index, (member, header) in enumerate(chunks):
        start, count = header["start"], header["components"]
        if start != covered:
            problems.append(f"{member} starts at {jars[start]}, but the boot images before it end at "
                            f"{jars[covered] if covered < len(jars) else 'the end'}, so ART leaves the jars "
                            "between them out of every boot image")
        if start + count > len(jars):
            problems.append(f"{member} holds {count} jars, but the boot class path has {len(jars) - start} "
                            "from it on, so ART does not load it")
        if index and not extends_guest_images(chunks[:index], header):
            problems.append(f"{member} extends another boot image than the guest's "
                            f"{', '.join(Path(m).name for m, _ in chunks[:index])} (it names "
                            f"{header['boot_components']} components, checksum {header['boot_checksum']:08x}), "
                            "so ART does not load it")
        for stem in boot_image_component_stems(names, header, jars):
            folder = f"SYSTEM/framework/{COMPILED_ISA}/{stem}"
            for file in (folder + ".art", folder + ".oat", boot_image_vdex_member(names, stem)):
                if file not in names:
                    problems.append(f"{file} is missing, so ART does not load {Path(member).name}")
        covered = start + count
    for leftover in boot_image_leftovers(names, read, bootclasspath):
        problems.append(f"{leftover} is a boot image file of no boot image ART loads (they are named "
                        "boot.art and boot-<first jar>.art)")
    return problems


def boot_image_vdex(index, jar):
    """The vdex of the primary boot image's `index`th jar (boot.vdex for the first, then one
    named after each jar), where the system partition keeps it: beside the images' folder, which
    links to it."""
    stem = "boot" if index == 0 else f"boot-{Path(jar).stem}"
    return f"SYSTEM/framework/{stem}.vdex"


def system_jar_member(jar):
    """The target_files member of a boot class path jar of the system partition, or None for a
    jar of an APEX."""
    return "SYSTEM" + jar[len("/system"):] if jar.startswith("/system/") else None


def stale_boot_jars(names, read, bootclasspath):
    """The boot class path jars of the system partition in a boot image whose dex is not the dex
    the image was compiled from (the checksums its vdex was made for). A vdex of an image compiled
    as a single image holds the checksums of all its jars; one that holds a jar of an APEX, which
    the target_files has only inside the APEX, is not checked."""
    jars = bootclasspath.split(":")
    stale = []
    for _, header in boot_image_chunks(names, read, bootclasspath):
        stems = boot_image_component_stems(names, header, jars)
        start, count = header["start"], header["components"]
        groups = ([(stem, [jars[start + i]]) for i, stem in enumerate(stems)] if len(stems) > 1
                  else [(stems[0], jars[start:start + count])])
        for stem, group in groups:
            members = [system_jar_member(jar) for jar in group]
            if None in members:
                continue
            vdex = boot_image_vdex_member(names, stem)
            if vdex not in names or any(member not in names for member in members):
                stale += group
                continue
            dex = [checksum for member in members for checksum in apk_dex_checksums(read(member))]
            if vdex_checksums(read(vdex)) != dex:
                stale += group
    return stale


def boot_image_command(dex2oat, root, out, jars, base, filter, profiles=(), dirty=None,
                       preloaded=None, extra=(), base_images=(), deps=(), single_image=False):
    """The dex2oat command line the build compiles a boot image with (build/soong's
    buildBootImageVariant), aimed at the guest (COMPILED_ISA): `jars` (device paths, their copies
    under `root`) into `out`. A primary image is mapped at `base`; an extension is compiled against
    `base_images` (device paths of the images before it) with the boot class path `deps`, every
    jar up to its own. Like the build, it names every image boot.art (and boot.oat), and dex2oat
    names the files after the jars as ART looks for them: boot.art and boot-<jar>.art for the
    primary image, boot-<first jar>.art on for an extension."""
    # The build's own boot image heap (dalvik.vm.image-dex2oat-Xms and -Xmx, 64m each). The debug
    # dex2oat keeps its heap in the low 4 GiB, where the primary image is mapped too, and the
    # concurrent mark-compact collector reserves a from-space of the heap's size plus its
    # alignment there: -Xmx1024m asked for 2 GiB less a page and aborted on the CI runner.
    cmd = [dex2oat, "--avoid-storing-invocation",
           "--runtime-arg", "-Xms64m", "--runtime-arg", "-Xmx64m"]
    cmd += [f"--profile-file={profile}" for profile in profiles]
    if dirty is not None:
        cmd.append(f"--dirty-image-objects={dirty}")
    if base_images:
        cmd += ["--runtime-arg", "-Xbootclasspath:" + ":".join(f"{root}{jar}" for jar in deps),
                "--runtime-arg", "-Xbootclasspath-locations:" + ":".join(deps),
                "--boot-image=" + ":".join(f"{root}{image}" for image in base_images)]
    else:
        cmd.append(f"--base={base:#x}")
    if preloaded is not None:
        cmd.append(f"--preloaded-classes={preloaded}")
    cmd += [f"--dex-file={root}{jar}" for jar in jars]
    cmd += [f"--dex-location={jar}" for jar in jars]
    cmd += [
        "--generate-debug-info", "--generate-build-id", "--image-format=lz4hc",
        f"--oat-symbols={Path(out) / 'symbols' / 'boot.oat'}",
        f"--oat-file={Path(out) / 'boot.oat'}",
        f"--oat-location=/system/framework/{COMPILED_ISA}/boot.oat",
        f"--image={Path(out) / 'boot.art'}",
        f"--instruction-set={COMPILED_ISA}", f"--android-root={root}/empty",
        "--no-inline-from=core-oj.jar", "--force-determinism", "--abort-on-hard-verifier-error",
        "--strip", f"--compiler-filter={filter}",
    ]
    if single_image:
        cmd.append("--single-image")
    cmd += [f"--instruction-set-variant={COMPILED_ISA_VARIANT}", "--instruction-set-features=default", *extra]
    return cmd


def boot_image_member(path, names=()):
    """Where the system partition keeps a boot image file dex2oat made: the .art and .oat files
    in framework/<isa>/, the .vdex files where the published build has them
    (boot_image_vdex_member)."""
    if path.suffix == ".vdex":
        return boot_image_vdex_member(names, path.stem)
    return f"SYSTEM/framework/{COMPILED_ISA}/{path.name}"


def boot_profile_commands(profman, profile, jars, root, old_jars, listing, updated):
    """The profman command lines that carry the published boot image profile over to the jars
    that changed: the first lists its classes and methods (a text profile, as the build's own
    boot-image-profile.txt) from the jars it was made for, `old_jars` (device path to the published
    jar) in place of the changed ones; the second makes a boot profile of that list for the jars
    the image has, as the build makes SYSTEM/etc/boot-image.prof. The binary profile names each
    jar's dex checksum, and dex2oat finds nothing in it for a jar whose dex is another, so without
    this framework.jar's classes would be left out of the boot image and its code uncompiled."""
    locations = [f"--dex-location={jar}" for jar in jars]
    dump = [profman, f"--profile-file={profile}", "--dump-classes-and-methods",
            *[f"--apk={old_jars.get(jar, f'{root}{jar}')}" for jar in jars], *locations]
    create = [profman, "--output-profile-type=boot", f"--create-profile-from={listing}",
              *[f"--apk={root}{jar}" for jar in jars], *locations, f"--reference-profile-file={updated}"]
    return dump, create


def updated_boot_profile(profman, profile, jars, root, old_jars, out, env):
    """The published boot image profile made for the jars the image has (boot_profile_commands),
    or the published one when profman cannot make it."""
    listing, updated = out / "boot-image-profile.txt", out / "boot-image.prof"
    dump, create = boot_profile_commands(profman, profile, jars, root, old_jars, listing, updated)
    try:
        with open(listing, "wb") as text:
            run(*dump, env=env, stdout=text)
        run(*create, env=env)
    except subprocess.CalledProcessError:
        print("profman could not carry the boot image profile over to the changed jars, so the "
              "boot image is compiled with the published one", flush=True)
        return profile
    print(f"carried the boot image profile over to {', '.join(sorted(old_jars))}: "
          f"{len(listing.read_bytes().splitlines())} classes and methods", flush=True)
    return updated


def rebuild_boot_images(z, names, root, work, dex2oat, extra, env, bootclasspath, profman=None,
                        old_jars=None):
    """Compiles the guest's boot images again from the jars in the signed target_files `z`
    (rebuild_boot_images' notes above), in place of the published ones under `root`, where the
    apps are compiled against them next. `old_jars` maps each changed jar (its device path) to
    the published one, for the boot image profile (updated_boot_profile). Returns the members it
    made, by name, and the boot image members the image no longer has: the published ones of no
    boot image ART loads (boot_image_leftovers) and those of other instruction sets, whose vdex
    files it replaced."""
    jars = bootclasspath.split(":")
    out = Path(work) / "boot-image"
    shutil.rmtree(out, ignore_errors=True)
    inputs = out / "inputs"
    inputs.mkdir(parents=True)

    def written(member):
        if member not in names:
            return None
        path = inputs / Path(member).name
        path.write_bytes(z.read(member))
        return path

    chunks = boot_image_chunks(names, z.read, bootclasspath)
    if not chunks:
        raise ValueError(f"the image has no {COMPILED_ISA} boot image to compile again")
    framework_profile = written(BOOT_IMAGE_PROFILE)
    if framework_profile is not None and old_jars and profman is not None:
        old = {}
        for jar, data in old_jars.items():
            old[jar] = inputs / "published" / Path(jar).name
            old[jar].parent.mkdir(parents=True, exist_ok=True)
            old[jar].write_bytes(data)
        primary = chunks[0][1]
        framework_profile = updated_boot_profile(profman, framework_profile, jars[:primary["components"]],
                                                 root, old, inputs, env)
    dirty = written(BOOT_IMAGE_DIRTY_OBJECTS)
    preloaded = written(BOOT_IMAGE_PRELOADED_CLASSES)
    removed = set(boot_image_leftovers(names, z.read, bootclasspath)) | set(other_isa_boot_images(names))
    for member in sorted(removed):
        print(f"removing {member}: it is no part of the guest's boot images", flush=True)
        (root / "system" / member[len("SYSTEM/"):]).unlink(missing_ok=True)
    compiled, images, first = {}, [], 0
    for member, header in chunks:
        start, count = header["start"], header["components"]
        image_jars = jars[start:start + count]
        if start != first or len(image_jars) != count:
            raise ValueError(f"{member} holds the boot class path's jars {start} to {start + count - 1}, but "
                             f"the images before it end at {first} and the boot class path has {len(jars)}")
        name = Path(member).stem
        keys = oat_key_values(z.read(member[:-len(".art")] + ".oat"))
        filter = keys.get("compiler-filter", "speed-profile")
        profiles = []
        if filter == "speed-profile":
            profiles = [framework_profile] if framework_profile is not None else []
            for apex in sorted({jar.split("/")[2] for jar in image_jars if jar.startswith("/apex/")}):
                profile = root / "apex" / apex / APEX_BOOT_IMAGE_PROFILE
                if profile.is_file():
                    profiles.append(profile)
        # A multi-image has an image file per jar; an image of several jars in one file was
        # compiled as a single image.
        stems = boot_image_component_stems(names, header, jars)
        single = count > 1 and len(stems) == 1
        chunk = out / name
        (chunk / "symbols").mkdir(parents=True)
        # The build gives only the primary image the preloaded classes (the mainline extension's
        # configuration names none).
        run(*boot_image_command(dex2oat, root, chunk, image_jars, header["begin"], filter, profiles,
                                dirty, None if images else preloaded, extra, base_images=images, deps=jars[:start + count],
                                single_image=single),
            env=dict(env, ANDROID_LOG_TAGS="*:e"))
        made = sorted(path for path in chunk.iterdir() if path.is_file() and path.suffix in BOOT_IMAGE_SUFFIXES)
        expected = sorted(stem + suffix for stem in stems for suffix in BOOT_IMAGE_SUFFIXES)
        if sorted(path.name for path in made) != expected:
            raise ValueError(f"dex2oat made {', '.join(path.name for path in made)} for {name}, but ART "
                             f"loads {', '.join(expected)}")
        for path in made:
            data = path.read_bytes()
            target = boot_image_member(path, names)
            compiled[target] = data
            host = root / "system" / target[len("SYSTEM/"):]
            host.parent.mkdir(parents=True, exist_ok=True)
            if host.is_symlink():
                host.unlink()
            host.write_bytes(data)
        print(f"compiled the boot image {name} ({count} jars, {filter}): "
              f"{sum(len(path.read_bytes()) for path in made) >> 10} KiB", flush=True)
        images.append(f"/system/framework/{name}.art")
        first += count
    shutil.rmtree(out, ignore_errors=True)
    return compiled, removed - set(compiled)


def boot_image_jar_jobs(names, read):
    """The framework jars whose odex the image ships and that compile_jobs does not compile: the
    system server's (those of APEXes too, whose odex is in /system/framework/oat) and the other
    jars of the framework folders, [{"jar": member or None, "location": device path, "odex":
    member, "filter": f, "classpath": c, "app_image": bool}], each with the filter and the shared
    libraries the published build compiled it with. A jar of an APEX has no member of its own."""
    names = set(names)
    record = json.loads(read(PREBUILT_OAT_RECORD)) if PREBUILT_OAT_RECORD in names else {}
    pattern = re.compile(rf"((?:{'|'.join(FRAMEWORK_OAT_PARTITIONS)})/framework)/oat/{COMPILED_ISA}/([^/]+)\.odex")
    jobs = []
    for odex in sorted(names):
        match = pattern.fullmatch(odex)
        if not match:
            continue
        stem = match.group(2)
        if stem.startswith("apex@"):
            # apex@com.android.wifi@javalib@service-wifi.jar@classes
            parts = stem.split("@")
            jar, location = None, "/" + "/".join(parts[:-1])
        else:
            jar = f"{match.group(1)}/{stem}.jar"
            if jar not in names or jar in record:
                continue
            location = device_path(jar)
        keys = oat_key_values(read(odex))
        jobs.append({"jar": jar, "location": location, "odex": odex,
                     "filter": keys.get("compiler-filter", "speed"),
                     "classpath": keys.get("classpath", DEFAULT_CLASS_LOADER_CONTEXT),
                     "app_image": odex[:-len(".odex")] + ".art" in names})
    return jobs


def compiled_against(odex, expected):
    """Whether an odex was compiled against the boot images whose checksums are `expected`
    (boot_image_checksums): its bootclasspath-checksums start with them."""
    found = oat_key_values(odex).get("bootclasspath-checksums", "")
    return found == expected or found.startswith(expected + ":")


def check_compiled_against(odex, expected, location):
    """Stops the image at the first odex dex2oat compiled against other boot images than
    `expected`: dex2oat only logs a boot image it cannot load and compiles against the images
    before it, and ART would throw every such odex away."""
    if not compiled_against(odex, expected):
        found = oat_key_values(odex).get("bootclasspath-checksums", "")
        raise ValueError(f"dex2oat compiled {location} against boot images {found.split(':d/')[0]}, not "
                         f"the guest's {expected}: it could not load all of them")


def compile_boot_image_jars(z, names, root, out, dex2oat, extra, env, bootclasspath, boot_images,
                            compiled, sizes, expected=None):
    """Compiles each framework jar boot_image_jar_jobs lists again, against the boot images
    rebuild_boot_images made under `root`, with the filter, shared libraries and app image the
    published build compiled it with, and its profile (the binary one the build installs beside
    the jar, <jar>.prof); adds the files to `compiled` and their size to `sizes`. A jar compiled
    with speed-profile that has no profile beside it is compiled with speed, which compiles all
    of what speed-profile compiles."""
    for job in boot_image_jar_jobs(names, z.read):
        location = job["location"]
        host_jar = root / location.lstrip("/")
        if not host_jar.is_file():
            raise ValueError(f"{job['odex']} is compiled from {location}, which the image does not have")
        profile = None
        if job["jar"] is not None and job["jar"] + ".prof" in names:
            profile = out / "profiles" / (job["jar"] + ".prof")
            profile.parent.mkdir(parents=True, exist_ok=True)
            profile.write_bytes(z.read(job["jar"] + ".prof"))
        elif job["jar"] is None and Path(f"{host_jar}.prof").is_file():
            profile = Path(f"{host_jar}.prof")
        filter = job["filter"]
        if filter == "speed-profile" and profile is None:
            print(f"{location}: the published build compiled it with speed-profile and no profile is "
                  "beside it, so it is compiled with speed", flush=True)
            filter = "speed"
        odex = out / job["odex"]
        odex.parent.mkdir(parents=True, exist_ok=True)
        run(*dex2oat_command(dex2oat, host_jar, location, odex, root, bootclasspath, boot_images,
                             class_loader_contexts(job["classpath"], root), filter,
                             profile=profile if filter == "speed-profile" else None, extra=extra,
                             app_image=odex.with_suffix(".art") if job["app_image"] else None,
                             oat_location=device_path(job["odex"])),
            env=dict(env, ANDROID_LOG_TAGS="*:e"))
        if expected is not None:
            check_compiled_against(odex.read_bytes(), expected, location)
        stem = job["odex"][:-len(".odex")]
        members = [job["odex"], stem + ".vdex"] + ([stem + ".art"] if job["app_image"] else [])
        for member in members:
            compiled[member] = (out / member).read_bytes()
        sizes[location] = sum(len(compiled[member]) for member in members)
        print(f"compiled {location} with {filter} against the new boot images: {sizes[location] >> 10} KiB",
              flush=True)


def system_server_apexes(names):
    """The APEXes whose jars have their odex in a framework/oat folder, by name, each with the
    member that holds it."""
    found = {}
    for name in names:
        match = re.search(rf"/framework/oat/{COMPILED_ISA}/apex@([^@/]+)@", name)
        if not match or match.group(1) in found:
            continue
        apex = match.group(1)
        members = [f"{p}/apex/{apex}{ext}" for p in PARTITION_DIRS for ext in (".apex", ".capex")
                   if f"{p}/apex/{apex}{ext}" in names]
        if not members:
            raise ValueError(f"{name} is compiled from the {apex} APEX, which no partition has")
        found[apex] = members[0]
    return found


def boot_image_problems(z):
    """What is wrong with the boot images in a target_files: a jar of the system partition on the
    boot class path that is not the dex the primary image was compiled from, an extension
    compiled against another primary image, or a framework jar's or an app's odex compiled
    against other boot images than the guest's (the primary image and every extension, as ART
    finds them: boot_image_chunks), the chain itself broken (boot_image_chain_problems), or an
    app image (.art beside an odex) made against other boot images."""
    names = set(z.namelist())
    if FRAMEWORK_ODEX not in names:
        return []
    bootclasspath = oat_key_values(z.read(FRAMEWORK_ODEX)).get("bootclasspath", "")
    chunks = boot_image_chunks(names, z.read, bootclasspath)
    if not chunks:
        return []
    problems = []
    for jar in stale_boot_jars(names, z.read, bootclasspath):
        problems.append(f"{jar} is not the dex the boot image was compiled from, so ART throws the boot "
                        "image away and every process runs the framework interpreted")
    problems += boot_image_chain_problems(names, z.read, bootclasspath)
    expected = boot_image_checksums(names, z.read, bootclasspath)
    pattern = re.compile(rf"(?:{'|'.join(PARTITION_DIRS)})/.+/oat/{COMPILED_ISA}/[^/]+\.odex")
    for odex in sorted(names):
        if not pattern.fullmatch(odex):
            continue
        if not compiled_against(z.read(odex), expected):
            found = oat_key_values(z.read(odex)).get("bootclasspath-checksums", "")
            problems.append(f"{odex} was compiled against boot images {found.split(':d/')[0]}, but the "
                            f"guest's are {expected}, so ART throws it away")
    images = re.compile(rf"(?:{'|'.join(PARTITION_DIRS)})/.+/oat/{COMPILED_ISA}/[^/]+\.art")
    for image in sorted(names):
        if not images.fullmatch(image):
            continue
        try:
            header = art_header(z.read(image))
        except ValueError:
            problems.append(f"{image} is not an app image, so ART does not load it")
            continue
        if not extends_guest_images(chunks, header):
            problems.append(f"{image} was made against other boot images than the guest's {expected} (it "
                            f"names {header['boot_components']} components, checksum "
                            f"{header['boot_checksum']:08x}), so ART does not load it")
    return problems


def compiled_app_problems(z):
    """What is wrong with the compiled system apps in a target_files: an odex or vdex
    missing, made for another dex than the APK's, with a filter other than speed or
    speed-profile, against another boot image than the framework's, or for other shared
    libraries than the build's own."""
    names = set(z.namelist())
    problems = []
    framework = oat_key_values(z.read(FRAMEWORK_ODEX)) if FRAMEWORK_ODEX in names else {}
    for apk in COMPILED_APPS:
        if apk not in names:
            if apk == SETTINGS_APP:
                problems.append(f"{apk} is missing")
            continue
        odex, vdex = oat_files(apk)
        if odex not in names or vdex not in names:
            problems.append(f"{apk} is not compiled ({odex} or its vdex is missing), so it runs "
                            "interpreted and every screen opens slowly")
            continue
        made_for = vdex_checksums(z.read(vdex))
        dex = apk_dex_checksums(z.read(apk))
        if made_for != dex:
            problems.append(f"{vdex} was made for dex checksums {made_for}, but the APK's are {dex}, "
                            "so ART throws the odex away")
        keys = oat_key_values(z.read(odex))
        if keys.get("compiler-filter") not in ("speed", "speed-profile"):
            problems.append(f"{odex} is compiled with {keys.get('compiler-filter')}, not speed")
        if apk == SETTINGS_APP and keys.get("compiler-filter") != "speed":
            problems.append(f"{odex} is compiled with {keys.get('compiler-filter')}, not speed")
        if framework and keys.get("bootclasspath-checksums") != framework.get("bootclasspath-checksums"):
            problems.append(f"{odex} was compiled against boot image {keys.get('bootclasspath-checksums')}, "
                            f"but the guest's is {framework.get('bootclasspath-checksums')}")
        published = factory_odex(apk)
        expected = (oat_key_values(z.read(published)).get("classpath") if published in names
                    else DEFAULT_CLASS_LOADER_CONTEXT)
        if keys.get("classpath") != expected:
            problems.append(f"{odex} was compiled for shared libraries {keys.get('classpath')}, but "
                            f"the app loads {expected}")
    return problems


# The apps the published build compiled in their own partition (not in system_other): each
# APK's odex, vdex and app image (.art) beside it, the filter and the shared libraries it was
# compiled with. make-image.py records them from the published target_files, before any
# edit, in the target_files it makes, so the image can be checked against them: signing
# leaves an APK's dex as it is, so their odex files stay valid, but an APK whose dex DSA
# edits is compiled again, with the same filter, against the same boot image.
PREBUILT_OAT_RECORD = "META/dsa_prebuilt_oat.json"
PREBUILT_OAT_PARTITIONS = "|".join(PARTITION_DIRS)


def prebuilt_oat(names, read):
    """{apk: {"files": [odex, vdex, art...], "filter": f, "classpath": c}} for each APK in a
    target_files whose member names are `names` that has its odex in its own partition, and
    for each jar make-image.py edits (EDITED_JARS) that has its odex beside it, for the guest's
    instruction set. `read` reads a member."""
    names = set(names)
    found = {}
    for odex in sorted(names):
        m = re.fullmatch(rf"((?:{PREBUILT_OAT_PARTITIONS})/.+)/oat/{COMPILED_ISA}/([^/]+)\.odex", odex)
        if not m:
            continue
        source = next((f"{m.group(1)}/{m.group(2)}{ext}" for ext in (".apk", ".jar")
                       if f"{m.group(1)}/{m.group(2)}{ext}" in names
                       and (ext == ".apk" or f"{m.group(1)}/{m.group(2)}{ext}" in EDITED_JARS)), None)
        if source is None:
            continue
        keys = oat_key_values(read(odex))
        found[source] = {
            "files": [odex] + [odex[:-len(".odex")] + ext for ext in (".vdex", ".art")
                               if odex[:-len(".odex")] + ext in names],
            "filter": keys.get("compiler-filter"),
            "classpath": keys.get("classpath", DEFAULT_CLASS_LOADER_CONTEXT),
        }
    return found


def prebuilt_oat_problems(z):
    """What is wrong with the apps the published build compiled (PREBUILT_OAT_RECORD) in a
    target_files: an APK or one of its compiled files gone, a vdex made for another dex than
    the APK's, an odex compiled with another filter than the published build's, or against
    another boot image than the framework's."""
    names = set(z.namelist())
    if PREBUILT_OAT_RECORD not in names:
        return [f"{PREBUILT_OAT_RECORD} is missing, so nothing says which apps the published build "
                "shipped compiled"]
    framework = oat_key_values(z.read(FRAMEWORK_ODEX)) if FRAMEWORK_ODEX in names else {}
    problems = []
    for apk, entry in sorted(json.loads(z.read(PREBUILT_OAT_RECORD)).items()):
        if apk not in names:
            problems.append(f"{apk} is gone, though the published build ships it compiled")
            continue
        missing = [member for member in entry["files"] if member not in names]
        if missing:
            problems.append(f"{apk} lost {', '.join(missing)}, which the published build ships, so it "
                            "runs interpreted until Android compiles it again")
            continue
        odex = entry["files"][0]
        vdex = odex[:-len(".odex")] + ".vdex"
        made_for, dex = vdex_checksums(z.read(vdex)), apk_dex_checksums(z.read(apk))
        if made_for != dex:
            problems.append(f"{vdex} was made for dex checksums {made_for}, but the APK's are {dex}, "
                            "so ART throws the odex away")
        keys = oat_key_values(z.read(odex))
        # An app compiled with speed-profile that carries no profile of its own is compiled
        # again with speed, which compiles all of what speed-profile compiles.
        if keys.get("compiler-filter") not in {entry["filter"]} | (
                {"speed"} if entry["filter"] == "speed-profile" else set()):
            problems.append(f"{odex} is compiled with {keys.get('compiler-filter')}, but the published "
                            f"build compiled it with {entry['filter']}")
        if framework and keys.get("bootclasspath-checksums") != framework.get("bootclasspath-checksums"):
            problems.append(f"{odex} was compiled against boot image {keys.get('bootclasspath-checksums')}, "
                            f"but the guest's is {framework.get('bootclasspath-checksums')}")
    return problems


def compile_jobs(names, read, boot_image_rebuilt=False):
    """What compile_apps compiles in a signed target_files: [(apk, filter, class loader
    context, whether it has an app image)]. COMPILED_APPS come first, their filter None (speed,
    or speed-profile when the APK carries a profile, see compiler_filter). Then each app the
    published build compiled (PREBUILT_OAT_RECORD) whose odex no longer matches its APK's dex,
    with the filter, the shared libraries and the app image it was compiled with; with
    `boot_image_rebuilt`, every one of them, as each odex names the boot image it was compiled
    against (rebuild_boot_images)."""
    names = set(names)
    jobs = []
    record = json.loads(read(PREBUILT_OAT_RECORD)) if PREBUILT_OAT_RECORD in names else {}
    for apk in COMPILED_APPS:
        if apk not in names:
            continue
        published = factory_odex(apk)
        context = (oat_key_values(read(published)).get("classpath", DEFAULT_CLASS_LOADER_CONTEXT)
                   if published in names else DEFAULT_CLASS_LOADER_CONTEXT)
        # An app the published build shipped with an app image keeps one: it is made against the
        # boot images too, so the published one cannot stay.
        jobs.append((apk, None, context, any(member.endswith(".art")
                                             for member in record.get(apk, {}).get("files", []))))
    for apk, entry in sorted(record.items()):
        if apk in COMPILED_APPS or apk not in names:
            continue
        vdex = entry["files"][0][:-len(".odex")] + ".vdex"
        if (not boot_image_rebuilt and vdex in names
                and vdex_checksums(read(vdex)) == apk_dex_checksums(read(apk))):
            continue
        app_image = any(member.endswith(".art") for member in entry["files"])
        jobs.append((apk, entry["filter"], entry["classpath"], app_image))
    return jobs


# The key apexer signs a repacked APEX payload with. Signing gives every APEX the image's
# payload key and container key afterwards, and packs the payload once more as it signs the
# apps inside, so this key never reaches the image.
APEX_REPACK_KEY = "external/avb/test/data/testkey_rsa4096.pem"
APEX_REPACK_META = ["apex_manifest.pb", "apex_build_info.pb", "apex_manifest.json"]


def apex_tool_path(otatools):
    """The folders apexer and apex_compression_tool look for the tools they run in."""
    return f"{Path(otatools).resolve() / 'bin'}:{os.environ.get('PATH', '')}"


def apex_repack_command(otatools, meta, payload, image):
    """apexer's command line that packs the folder `payload` into an APEX payload image with
    the manifest and the build information (file contexts, filesystem, ownership) the APEX
    in `meta` was built with: the command sign_target_files_apks runs when it packs an APEX
    again after signing the apps in it."""
    otatools = Path(otatools)
    cmd = [otatools / "bin/apexer", "--force", "--payload_only", "--do_not_check_keyname",
           "--apexer_tool_path", apex_tool_path(otatools),
           "--manifest", meta / "apex_manifest.pb", "--build_info", meta / "apex_build_info.pb",
           "--key", otatools / APEX_REPACK_KEY]
    if (meta / "apex_manifest.json").exists():
        cmd += ["--manifest_json", meta / "apex_manifest.json"]
    return cmd + [payload, image]


def apex_payload(data, name, otatools, folder, env):
    """Unpacks an APEX, or a compressed APEX (`name` ends .capex), into `folder`: the APEX
    itself (folder/original.apex) and its payload's files (folder/payload)."""
    otatools = Path(otatools)
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir(parents=True)
    apex = folder / "original.apex"
    if name.endswith(".capex"):
        with zipfile.ZipFile(io.BytesIO(data)) as capex:
            apex.write_bytes(capex.read(CAPEX_ORIGINAL))
    else:
        apex.write_bytes(data)
    run(otatools / "bin/deapexer", "--debugfs_path", otatools / "bin/debugfs_static",
        "--fsckerofs_path", otatools / "bin/fsck.erofs", "extract", apex, folder / "payload", env=env)
    return apex, folder / "payload"


def edit_apex_apks(data, name, edit, otatools, work):
    """An APEX (or a compressed APEX), `data`, with each APK in its payload replaced by
    edit(apk, its name), packed again as sign_target_files_apks packs one: the payload image
    by apexer with the APEX's own manifest and build information, put back in the APEX, and
    compressed again when it was. Signing then signs the apps in it, the payload and the
    container with the image's keys, as for every APEX. Returns `data` when no APK changed."""
    otatools = Path(otatools).resolve()
    env = dict(os.environ, PATH=apex_tool_path(otatools))
    folder = Path(work).resolve() / f"apex-{Path(name).stem}"
    apex, payload = apex_payload(data, name, otatools, folder, env)
    changed = False
    for apk in sorted(payload.rglob("*.apk")):
        before = apk.read_bytes()
        after = edit(before, f"{name}:{apk.relative_to(payload).as_posix()}")
        if after != before:
            apk.write_bytes(after)
            changed = True
    if not changed:
        shutil.rmtree(folder, ignore_errors=True)
        return data
    meta = folder / "meta"
    meta.mkdir()
    with zipfile.ZipFile(apex) as z:
        for member in APEX_REPACK_META:
            if member in z.namelist():
                (meta / member).write_bytes(z.read(member))
    # apexer writes the manifest into the payload itself, as signing's repack does.
    for leftover in ("apex_manifest.pb", "apex_manifest.json"):
        (payload / leftover).unlink(missing_ok=True)
    shutil.rmtree(payload / "lost+found", ignore_errors=True)
    image = folder / "apex_payload.img"
    run(*apex_repack_command(otatools, meta, payload, image), env=env)
    repacked = folder / "repacked.apex"
    with zipfile.ZipFile(apex) as zin, zipfile.ZipFile(repacked, "w") as zout:
        for info in zin.infolist():
            if info.filename != "apex_payload.img":
                zout.writestr(info, zin.read(info))
        zout.write(image, "apex_payload.img", compress_type=zipfile.ZIP_STORED)
    if name.endswith(".capex"):
        compressed = folder / "repacked.capex"
        run(otatools / "bin/apex_compression_tool", "compress", "--apex_compression_tool_path",
            apex_tool_path(otatools), "--input", repacked, "--output", compressed, env=env)
        repacked = compressed
    result = repacked.read_bytes()
    shutil.rmtree(folder, ignore_errors=True)
    return result


def edit_permission_apex(data, name, otatools, work, replacement=None):
    """The permission APEX with PermissionController's lists edited (see
    permission_controller_edits), and with `replacement`, PermissionController built from
    dsa/apps, in place of the published APK first. Without otatools nothing can pack it again,
    and it is left as it is."""
    if otatools is None:
        print(f"not editing {name}: there is no otatools to pack it again", flush=True)
        return data

    def edit(apk, apk_name):
        if not apk_name.endswith("/" + PERMISSION_CONTROLLER_APK):
            return apk
        if replacement is not None:
            print(f"replacing {apk_name} with the app built from dsa/apps", flush=True)
            apk = replacement
        return edit_permission_controller_apk(apk, apk_name)

    return edit_apex_apks(data, name, edit, otatools, work)


def edit_apex_app(data, name, app, otatools, work, replacement):
    """The APEX `data` (`name` in target_files) with `replacement`, the module app `app` built
    from dsa/apps (the Bluetooth app), in place of the published APK of the same file name in its
    payload, packed again as edit_apex_apks packs one; signing then signs it with the image's
    keys. Without otatools nothing can pack it again, and it is left as it is."""
    if otatools is None:
        print(f"not replacing the {app['label']} app in {name}: there is no otatools to pack it again",
              flush=True)
        return data
    apk_file = Path(app["image"]).name

    def edit(apk, apk_name):
        if not apk_name.endswith("/" + apk_file):
            return apk
        print(f"replacing {apk_name} with the app built from dsa/apps", flush=True)
        return replacement

    return edit_apex_apks(data, name, edit, otatools, work)


def apk_edits_left(apk, code=None, controllers=None, dimensions=None, theme_attributes=None, keys=None):
    """What an APK still has of what edit_apk takes out or changes, given the same edits: the
    methods, controllers, preferences and compiled XML files edit_apk would change. An empty
    list means the APK has every edit (or nothing they apply to)."""
    left = []
    with zipfile.ZipFile(io.BytesIO(apk)) as z:
        files = set(z.namelist())
        for dex in (sorted(f for f in files if re.fullmatch(r"classes\d*\.dex", f)) if code else []):
            content = z.read(dex)
            if content[:4] != b"dex\n":
                continue
            try:
                left += [f"{dex}: {method}" for method in sorted(set(edit_dex(content, code)[1]))]
            except ValueError as error:
                left.append(f"{dex}: {error}")
        for xml, removed in (controllers or {}).items():
            if xml in files:
                _, found = remove_xml_elements(z.read(xml), "controller", set(removed))
                left += [f"{xml}: {controller}" for controller in found]
        for xml, removed in (keys or {}).items():
            if xml in files:
                _, found = remove_xml_elements(z.read(xml), "key", set(removed))
                left += [f"{xml}: {key}" for key in found]
        for xml, edits in (dimensions or {}).items():
            if xml in files and set_xml_dimensions(z.read(xml), edits)[1]:
                left.append(f"{xml}: " + ", ".join(f"{element} {attribute:#x} not {xml_value_text(dp)}"
                                                   for element, attribute, dp in edits))
        for xml, edits in (theme_attributes or {}).items():
            if xml in files and set_xml_theme_attributes(z.read(xml), edits)[1]:
                left.append(f"{xml}: " + ", ".join(f"{element} {attribute} not ?attr/{attribute}"
                                                   for element, attribute in edits))
    return left


def settings_list_end_problems(apk):
    """What Settings.apk lacks of the room below the last row of its pages (SETTINGS_LIST_END,
    SETTINGS_CODE_LIST_END): a layout or the Compose code that is not there at all, and what
    is there as Settings was built."""
    with zipfile.ZipFile(io.BytesIO(apk)) as z:
        files = set(z.namelist())
        defined = set()
        for dex in sorted(f for f in files if re.fullmatch(r"classes\d*\.dex", f)):
            content = z.read(dex)
            if content[:4] == b"dex\n":
                defined.update(dex_methods(content)[0])
    problems = [f"{xml} is missing" for xml in SETTINGS_LIST_END if xml not in files]
    problems += [f"{method} is missing" for method in SETTINGS_LIST_END_CLASSES if method not in defined]
    return problems + apk_edits_left(apk, code=SETTINGS_CODE_LIST_END, dimensions=SETTINGS_LIST_END)


def permission_controller_problems(signed, otatools, work, env):
    """What is wrong with PermissionController in a signed target_files: its lists without the
    room below their last row, looked for in the permission APEX the image ships."""
    with zipfile.ZipFile(signed) as z:
        found = [n for n in PERMISSION_APEXES if n in z.namelist()]
        if not found:
            return []
        data = z.read(found[0])
    folder = Path(work).resolve() / "apex-check"
    _, payload = apex_payload(data, found[0], otatools, folder, env)
    apks = sorted(payload.rglob(PERMISSION_CONTROLLER_APK))
    problems = [] if apks else [f"{found[0]} has no {PERMISSION_CONTROLLER_APK}"]
    for apk in apks:
        left = apk_edits_left(apk.read_bytes(), dimensions=permission_controller_edits())
        if left:
            problems.append(f"{found[0]}:{apk.relative_to(payload).as_posix()} still has {'; '.join(left)}, "
                            "so its lists end on the window's bottom edge")
    shutil.rmtree(folder, ignore_errors=True)
    return problems


def services_profiles(spec, inputs):
    """{SERVICES_JAR: [art-profile, art-profile-extra]}: the text profiles the inputs.json
    entry `spec` pins for services.jar, in the folder `inputs` fetch.sh put them in, in the
    order the published build concatenated them (its art-profile-combined)."""
    paths = []
    for key in (SERVICES_PROFILE_INPUT, SERVICES_PROFILE_INPUT + "_extra"):
        if key not in spec["files"]:
            raise ValueError(f"inputs.json names no {key} for build {spec['build_id']}, so the edited "
                             "services.jar could not be compiled with the published build's profile")
        path = inputs / spec["files"][key]["name"]
        if not path.exists():
            raise ValueError(f"{path} is missing: run dsa/guest/image/fetch.sh first")
        paths.append(path)
    return {SERVICES_JAR: paths}


# sign_target_files_apks builds the partition images itself once it has signed the apps
# (IMAGES/system.img and the rest, through add_img_to_target_files), from the contents as they are
# then, before compile_apps compiles anything. add_img_to_target_files -a after compile_apps only
# adds the images that are missing, so an image signing left kept the published build's boot
# images and odex beside the framework.jar and services.jar the image replaced, and none of the
# apps compile_apps compiled: the guest ran a boot image compiled for another framework.jar
# (artd reported its boot-framework.oat as made for other dex), and an app protected by Google
# Play's PairIP crashed at its start. Every partition image is therefore dropped once the
# contents change, and built again from them.
PARTITION_IMAGES_FOLDER = "IMAGES/"


def write_compiled_target_files(z, out, compiled, removed, rules):
    """Writes the target_files `z` to `out` with what compile_apps made: the members in
    `compiled` (name to bytes) in place of the ones of that name, the members in `removed` left
    out, the filesystem rules of `rules` (config member to lines) added, and none of the partition
    images (PARTITION_IMAGES_FOLDER), which add_img_to_target_files then builds from these
    contents."""
    with zipfile.ZipFile(out, "w", allowZip64=True) as zout:
        for info in z.infolist():
            if (info.filename in compiled or info.filename in removed
                    or info.filename.startswith(PARTITION_IMAGES_FOLDER)):
                continue
            data = z.read(info)
            if info.filename in rules:
                data = add_filesystem_config(data.decode(), rules[info.filename]).encode()
            zout.writestr(info, data)
        for member, data in compiled.items():
            info = zipfile.ZipInfo(member, date_time=(2008, 1, 1, 0, 0, 0))
            info.external_attr = 0o100644 << 16
            zout.writestr(info, data)


# What partition_image_problems compares between the target files and the partition images built
# from them: compiled code (boot images, odex, vdex and app images) and the boot class path's jars.
COMPILED_SUFFIXES = (".art", ".oat", ".odex", ".vdex")
EROFS_MAGIC_BYTES = struct.pack("<I", 0xE0F5E1E2)
SPARSE_MAGIC = struct.pack("<I", 0xED26FF3A)


def partition_image_checked(name, partition, jars):
    """Whether partition_image_problems compares the target_files member `name` of `partition`:
    compiled code, or a jar of the boot class path (`jars`, target_files members)."""
    return name.startswith(partition + "/") and (name.endswith(COMPILED_SUFFIXES) or name in jars)


def partition_image_problems(partition, names, read, image_names, image_read, bootclasspath):
    """What the image of `partition` (IMAGES/<partition>.img) carries other than the target
    files it was built from (`names` and `read`, regular files only), given the files the image
    holds as target_files members (`image_names` and `image_read`): compiled code or a boot class
    path jar that is missing from the image, another in it, or left in it after the image removed
    it. Each means the guest runs code compiled for other dex than it has."""
    jars = {system_jar_member(jar) for jar in bootclasspath.split(":") if jar} - {None}
    image = f"{PARTITION_IMAGES_FOLDER}{PARTITION_DIRS[partition]}.img"
    problems = []
    for name in sorted(n for n in names if partition_image_checked(n, partition, jars)):
        if name not in image_names:
            problems.append(f"{image} has no {device_path(name)}, which the image compiled")
        elif image_read(name) != read(name):
            problems.append(f"{image} holds another {device_path(name)} than the image made, so the guest "
                            "runs code compiled for other dex than it has")
    left = (n for n in image_names if partition_image_checked(n, partition, jars) and n not in names)
    for name in sorted(left):
        problems.append(f"{image} still has {device_path(name)}, which the image removed")
    return problems


def image_tree_members(root, partition):
    """The regular files of an extracted partition image under `root`, as target_files members
    ({member: path}). The system image holds the root file system with the system partition in
    system/; a symbolic link is left out, as target_files keeps it as a link."""
    base = root / "system" if partition == "SYSTEM" and (root / "system" / "build.prop").is_file() else root
    members = {}
    for path in base.rglob("*"):
        if path.is_file() and not path.is_symlink():
            members[f"{partition}/{path.relative_to(base).as_posix()}"] = path
    return members


def extract_partition_image(z, member, otatools, folder, env):
    """Extracts the erofs partition image `member` of the target_files `z` into `folder`/tree
    (an Android sparse image is unsparsed first) and returns that folder."""
    folder.mkdir(parents=True, exist_ok=True)
    image = folder / "partition.img"
    with z.open(member) as source, open(image, "wb") as target:
        shutil.copyfileobj(source, target, 1 << 22)
    with open(image, "rb") as f:
        head = f.read(1028)
    if head[:4] == SPARSE_MAGIC:
        raw = folder / "partition.raw"
        run(otatools / "bin/simg2img", image, raw, env=env)
        image.unlink()
        image = raw
        with open(image, "rb") as f:
            head = f.read(1028)
    if head[1024:1028] != EROFS_MAGIC_BYTES:
        raise ValueError(f"{member} is not an erofs image, so the image cannot check what it holds")
    tree = folder / "tree"
    run(otatools / "bin/fsck.erofs", f"--extract={tree}", image, env=env)
    image.unlink()
    return tree


def built_image_problems(signed, otatools, work, env):
    """What the partition images add_img_to_target_files built into the signed target_files carry
    other than its contents (partition_image_problems), one partition at a time."""
    problems = []
    with zipfile.ZipFile(signed) as z:
        infos = {i.filename: i for i in z.infolist()
                 if not i.filename.endswith("/") and not stat.S_ISLNK(i.external_attr >> 16)}
        names = set(infos)
        bootclasspath = (oat_key_values(z.read(FRAMEWORK_ODEX)).get("bootclasspath", "")
                         if FRAMEWORK_ODEX in names else "")
        jars = {system_jar_member(jar) for jar in bootclasspath.split(":") if jar} - {None}
        for partition, folder_name in PARTITION_DIRS.items():
            if not any(partition_image_checked(n, partition, jars) for n in names):
                continue
            member = f"{PARTITION_IMAGES_FOLDER}{folder_name}.img"
            if member not in names:
                problems.append(f"the signed target files have no {member} to check")
                continue
            folder = work / "image-check" / folder_name
            shutil.rmtree(folder, ignore_errors=True)
            tree = extract_partition_image(z, member, otatools, folder, env)
            built = {name: path for name, path in image_tree_members(tree, partition).items()
                     if partition_image_checked(name, partition, jars)}
            problems += partition_image_problems(partition, names, z.read, set(built),
                                                 lambda name: built[name].read_bytes(), bootclasspath)
            shutil.rmtree(folder, ignore_errors=True)
    return problems


def compile_apps(signed, tools_zip, otatools, work, env, profiles=None, published=None):
    """Compiles COMPILED_APPS in the signed target_files, and again each app or edited jar
    whose dex no longer matches the odex the published build shipped (compile_jobs), and adds
    their odex and vdex files and filesystem rules to it. `profiles` maps a jar to the text
    profiles (frameworks/base's art-profile format) the published build compiled it with.
    `published` is the published target_files, whose boot class path jars the boot image
    profile was made for. Returns the bytes each app's compiled files take."""
    tools = work / "dexpreopt-tools"
    with zipfile.ZipFile(tools_zip) as z:
        z.extractall(tools)
    for f in tools.iterdir():
        f.chmod(0o755)
    dex2oat = tools / "dex2oatd64"
    profman = tools / "profman"
    extra = (tools / "uffd_gc_flag.txt").read_text().split() if (tools / "uffd_gc_flag.txt").exists() else []
    root = (work / "dexpreopt-root").resolve()
    out = work / "dexpreopt-out"
    out.mkdir(parents=True, exist_ok=True)
    (root / "empty").mkdir(parents=True, exist_ok=True)

    with zipfile.ZipFile(signed) as z:
        names = set(z.namelist())
        framework = oat_key_values(z.read(FRAMEWORK_ODEX))
        bootclasspath = framework["bootclasspath"]
        boot_images = boot_image_locations(bootclasspath, framework["bootclasspath-checksums"])
        for partition, folder in PARTITION_DIRS.items():
            extract_tree(z, f"{partition}/framework/", root / folder / "framework")
        # framework.jar from the Framework build is not the dex the published boot image was
        # compiled from: the boot images, and everything compiled against them, are compiled
        # again (rebuild_boot_images), the system server's jars of the APEXes among them.
        stale = stale_boot_jars(names, z.read, bootclasspath)
        apexes = apex_jar_sources(bootclasspath, names)
        if stale:
            print(f"{', '.join(stale)} changed, so the boot images are compiled again", flush=True)
            apexes = {**system_server_apexes(names), **apexes}
        for apex, member in apexes.items():
            packed = work / "apex" / Path(member).name
            packed.parent.mkdir(parents=True, exist_ok=True)
            packed.write_bytes(z.read(member))
            if packed.suffix == ".capex":
                # A compressed APEX is a zip that holds the original one.
                decompressed = packed.with_suffix(".apex")
                with zipfile.ZipFile(packed) as capex:
                    decompressed.write_bytes(capex.read(CAPEX_ORIGINAL))
                packed = decompressed
            run(otatools / "bin/deapexer", "--debugfs_path", otatools / "bin/debugfs_static",
                "--fsckerofs_path", otatools / "bin/fsck.erofs", "extract", packed, root / "apex" / apex,
                env=env)
        for image in boot_images:
            if not (root / image.lstrip("/")).parent.joinpath(COMPILED_ISA, Path(image).name).exists():
                raise ValueError(f"the image has no {COMPILED_ISA} boot image at {image}")

        compiled, sizes, rules, removed = {}, {}, {}, set()
        if stale:
            old_jars = {}
            if published is not None:
                with zipfile.ZipFile(published) as p:
                    old_jars = {jar: p.read(system_jar_member(jar)) for jar in stale
                                if system_jar_member(jar) in p.namelist()}
            made, removed = rebuild_boot_images(z, names, root, work, dex2oat, extra, env, bootclasspath,
                                                profman=profman, old_jars=old_jars)
            compiled.update(made)
            sizes["boot images"] = sum(len(data) for data in compiled.values())
        else:
            # A boot image file of no image ART loads is not shipped either.
            removed = set(boot_image_leftovers(names, z.read, bootclasspath))
            for member in sorted(removed):
                print(f"removing {member}: it is no part of the guest's boot images", flush=True)
        # The boot images every odex and app image is compiled against: the new ones, as ART finds
        # them on the guest, checked before anything is compiled against them.
        view = (names - removed) | set(compiled)

        def current(member):
            return compiled[member] if member in compiled else z.read(member)

        chain = boot_image_chunks(view, current, bootclasspath)
        problems = boot_image_chain_problems(view, current, bootclasspath)
        if not chain or problems:
            raise ValueError("; ".join(problems or [f"the image has no {COMPILED_ISA} boot image"]))
        boot_images = boot_image_locations_of(chain)
        expected = boot_image_checksums(view, current, bootclasspath)
        if stale:
            print(f"the guest's boot images: {', '.join(boot_images)} ({expected})", flush=True)
            compile_boot_image_jars(z, names, root, out, dex2oat, extra, env, bootclasspath,
                                    boot_images, compiled, sizes, expected=expected)
        for apk in COMPILED_APPS:
            if apk not in names:
                print(f"not compiling {apk}: the image does not have it", flush=True)
        for apk, filter, context, app_image in compile_jobs(names, z.read, boot_image_rebuilt=bool(stale)):
            data = z.read(apk)
            host_apk = out / apk
            host_apk.parent.mkdir(parents=True, exist_ok=True)
            host_apk.write_bytes(data)
            location = device_path(apk)
            profile = None
            with zipfile.ZipFile(io.BytesIO(data)) as a:
                if filter in (None, "speed-profile") and EMBEDDED_PROFILE in a.namelist():
                    embedded = host_apk.with_suffix(".baseline.prof")
                    embedded.write_bytes(a.read(EMBEDDED_PROFILE))
                    profile = host_apk.with_suffix(".prof")
                    try:
                        run(profman, f"--profile-file={embedded}", f"--reference-profile-file={profile}",
                            f"--apk={host_apk}", f"--dex-location={location}",
                            "--copy-and-update-profile-key", env=env)
                    except subprocess.CalledProcessError:
                        print(f"{apk}: profman could not read its profile, so it is compiled with speed",
                              flush=True)
                        profile = None
            if profile is None and filter == "speed-profile" and apk in (profiles or {}):
                listing = host_apk.with_suffix(".profile.txt")
                listing.write_bytes(b"".join(Path(p).read_bytes() for p in profiles[apk]))
                profile = host_apk.with_suffix(".prof")
                try:
                    run(profman, f"--create-profile-from={listing}", f"--apk={host_apk}",
                        f"--dex-location={location}", f"--reference-profile-file={profile}", env=env)
                except subprocess.CalledProcessError:
                    print(f"{apk}: profman could not read the published build's profile, so it is "
                          "compiled with speed", flush=True)
                    profile = None
            if filter is None:
                filter = compiler_filter(apk, profile is not None)
            elif filter == "speed-profile" and profile is None:
                print(f"{apk}: the published build compiled it with speed-profile and the APK carries no "
                      "profile, so it is compiled with speed", flush=True)
                filter = "speed"
            odex_member, vdex_member = oat_files(apk)
            art_member = odex_member[:-len(".odex")] + ".art"
            odex = out / odex_member
            odex.parent.mkdir(parents=True, exist_ok=True)
            edited = apk in EDITED_APPS or apk not in COMPILED_APPS
            run(*dex2oat_command(dex2oat, host_apk, location, odex, root, bootclasspath, boot_images,
                                 class_loader_contexts(context, root), filter,
                                 profile=profile if filter == "speed-profile" else None,
                                 extra=extra + (["--abort-on-hard-verifier-error"] if edited else []),
                                 app_image=odex.with_suffix(".art") if app_image else None),
                env=dict(env, ANDROID_LOG_TAGS="*:e"))
            check_compiled_against(odex.read_bytes(), expected, location)
            members = [odex_member, vdex_member] + ([art_member] if app_image else [])
            if not app_image and art_member in names:
                # An app image is made against the boot images too; one left from the published
                # build would name the old ones.
                print(f"removing {art_member}: {apk} is compiled without an app image", flush=True)
                removed.add(art_member)
            for member in members:
                compiled[member] = (out / member).read_bytes()
            sizes[apk] = sum(len(compiled[member]) for member in members)
            kinds = ", ".join(Path(member).suffix[1:] for member in members)
            print(f"compiled {apk} with {filter}: {sizes[apk] >> 10} KiB of {kinds}", flush=True)
            config, app_rules = oat_filesystem_config(apk)
            if app_image:
                app_rules.append(f"{device_path(art_member).lstrip('/')} 0 0 644 capabilities=0x0")
            rules.setdefault(config, []).extend(app_rules)

        updated = signed.with_name(signed.stem + "-compiled.zip")
        write_compiled_target_files(z, updated, compiled, removed, rules)
    updated.replace(signed)
    with zipfile.ZipFile(signed) as z:
        problems = compiled_app_problems(z) + prebuilt_oat_problems(z) + boot_image_problems(z)
    if problems:
        raise ValueError("; ".join(problems))
    print(f"compiled system apps: {sum(sizes.values()) >> 20} MiB in all", flush=True)
    shutil.rmtree(root, ignore_errors=True)
    shutil.rmtree(out, ignore_errors=True)
    return sizes


def ramdisk(signed, otatools, work, out):
    """The vendor ramdisk followed by the generic one, as one gzip'd initrd."""
    parts = []
    with zipfile.ZipFile(signed) as z:
        for prefix, config in [("VENDOR_BOOT/RAMDISK/", "META/vendor_boot_filesystem_config.txt"), ("INIT_BOOT/RAMDISK/", "META/init_boot_filesystem_config.txt")]:
            root = work / prefix.split("/")[0].lower()
            shutil.rmtree(root, ignore_errors=True)
            src = work / "extract" / prefix
            extract_tree(z, prefix, src)
            src.mkdir(parents=True, exist_ok=True)
            cfg = work / f"{root.name}.fs_config"
            cfg.write_bytes(z.read(config))
            cpio = subprocess.run([otatools / "bin/mkbootfs", "-f", cfg, src], check=True, capture_output=True).stdout
            parts.append(gzip.compress(cpio, 9))
    out.write_bytes(b"".join(parts))


def verified_boot_partitions(vbmeta, otatools):
    """The partitions verified boot reads from the disk itself: those the top-level vbmeta
    chains to or holds a whole-partition hash of. Hashtree partitions live in super."""
    # avbtool is a native launcher in otatools, run as it is.
    result = subprocess.run([otatools / "bin/avbtool", "info_image", "--image", vbmeta],
                            capture_output=True, text=True)
    if result.returncode != 0:
        sys.exit(f"avbtool could not read {vbmeta.name}: {result.stderr.strip()}")
    info = result.stdout
    found, kind = [], None
    for line in info.splitlines():
        line = line.strip()
        if line.endswith("descriptor:"):
            kind = line
        elif line.startswith("Partition Name:") and kind in ("Chain Partition descriptor:", "Hash descriptor:"):
            found.append((kind.split()[0].lower(), line.split(":", 1)[1].strip()))
    return found


def unlisted_verified_boot_partitions(found, fstab):
    """The verified boot partitions outside vbmeta that lack a first-stage fstab entry.

    First-stage init creates by-name links only for partitions it is told it needs. AVB
    reads partitions a hash descriptor covers, so an omitted entry makes verification fail
    before /system can mount. Chained vbmeta images are resolved by the AVB loader.
    """
    listed = set()
    for line in fstab.splitlines():
        fields = line.split()
        if len(fields) >= 5 and not line.startswith("#") and "first_stage_mount" in fields[4].split(","):
            listed.add(fields[0].rsplit("/", 1)[-1])
    return [name for _, name in found if name not in listed]


def vbmeta_algorithm(info):
    """The signing algorithm `avbtool info_image` prints for a vbmeta image, `NONE` for one no key
    signs; None when it prints none."""
    for line in info.splitlines():
        if line.strip().startswith("Algorithm:"):
            return line.split(":", 1)[1].strip()
    return None


def unsigned_vbmeta_problems(found, info_of):
    """The problems with the signatures of the vbmeta images verified boot reads: the top-level
    vbmeta and every partition it chains to (`found`, from verified_boot_partitions) must be
    signed, or a locked boot refuses them. `info_of` gives `avbtool info_image`'s output for an
    image file of PARTITION_IMAGES, or None when the build made no such file."""
    problems = []
    files = {name[:-len("_a")]: file for name, file in PARTITION_IMAGES.items()}
    for name in ["vbmeta"] + [name for kind, name in found if kind == "chain"]:
        file = files.get(name)
        info = info_of(file) if file else None
        if info is None:
            problems.append(f"verified boot reads {name}'s vbmeta, which the build did not make")
            continue
        algorithm = vbmeta_algorithm(info)
        if algorithm in (None, "NONE"):
            problems.append(f"{file}'s vbmeta is signed by no key, so a locked boot refuses it "
                            f"(OK_NOT_SIGNED)")
    return problems


def standalone_vbmeta_entries(fstab):
    """The fstab entries that have first stage init check their partition's own vbmeta (avb_keys).
    A logical partition's own vbmeta is the one in its footer, which the build signs with no key:
    its hashtree is described by the chained vbmeta its avb= names. A locked boot logs that the
    footer is not signed (OK_NOT_SIGNED) before it falls back, so no entry asks for it."""
    entries = []
    for line in fstab.splitlines():
        fields = line.split()
        if line.startswith("#") or len(fields) < 5:
            continue
        if any(flag.split("=", 1)[0] == "avb_keys" for flag in fields[4].split(",")):
            entries.append(fields[1])
    return entries


def avbtool_info(otatools, image):
    """`avbtool info_image`'s output for `image`, or None when it is not there."""
    if not image.exists():
        return None
    result = subprocess.run([otatools / "bin/avbtool", "info_image", "--image", image],
                            capture_output=True, text=True)
    if result.returncode != 0:
        sys.exit(f"avbtool could not read {image.name}: {result.stderr.strip()}")
    return result.stdout


def system_disk(images, otatools, work, out):
    """Lays the system images out on the shared read-only system disk and converts it to a dynamic VHDX."""
    super_raw = work / "super.raw"
    super_img = images / "super.img"
    with open(super_img, "rb") as f:
        sparse = f.read(4) == b"\x3a\xff\x26\xed"
    if sparse:
        run(otatools / "bin/simg2img", super_img, super_raw)
    else:
        shutil.copy(super_img, super_raw)
    raw = work / "system.raw"
    needed = sum(size for _, size in SYSTEM_SMALL_PARTITIONS) + super_raw.stat().st_size + (128 << 20)
    # A whole number of 2 MiB: the host's direct-mapped mode attaches the disk as persistent
    # memory, which the guest maps in sections of that size.
    system_disk_size = ((needed + SYSTEM_DISK_ALIGNMENT - 1) // SYSTEM_DISK_ALIGNMENT) * SYSTEM_DISK_ALIGNMENT
    make_raw_disk(raw, system_disk_size)
    on_disk = {name for name, _ in SYSTEM_SMALL_PARTITIONS}
    found = verified_boot_partitions(images / "vbmeta.img", otatools)
    missing = [n for _, n in found if f"{n}_a" not in on_disk]
    if missing:
        sys.exit(f"verified boot reads {', '.join(missing)}, which the disk layout has no partition for")
    unlisted = unlisted_verified_boot_partitions(found, (HERE / "fstab.dsa").read_text())
    if unlisted:
        sys.exit(f"verified boot reads {', '.join(unlisted)}, which fstab.dsa does not list for first stage mount")
    unsigned = unsigned_vbmeta_problems(found, lambda file: avbtool_info(otatools, images / file))
    if unsigned:
        sys.exit("; ".join(unsigned))
    standalone = standalone_vbmeta_entries((HERE / "fstab.dsa").read_text())
    if standalone:
        sys.exit(f"fstab.dsa has first stage init check the unsigned footer vbmeta of {', '.join(standalone)} "
                 "(avb_keys); their hashtrees are in the chained vbmeta images")
    sgdisk = shutil.which("sgdisk") or str(otatools / "bin/sgdisk")
    cmd = [sgdisk, "--clear", f"--disk-guid={SYSTEM_DISK_GUID}"]
    number = 1
    for name, size in SYSTEM_SMALL_PARTITIONS:
        cmd += [f"--new={number}:0:+{size // 1024}K", f"--change-name={number}:{name}"]
        number += 1
    cmd += [f"--new={number}:0:+{super_raw.stat().st_size // 1024}K", f"--change-name={number}:super", f"--partition-guid={number}:{SUPER_UUID}", str(raw)]
    run(*cmd)
    materialize_backup_gpt(raw)
    layout = subprocess.run([sgdisk, "--print", raw], check=True, capture_output=True, text=True).stdout
    partitions = {}
    for line in layout.splitlines():
        m = re.match(r"\s*(\d+)\s+(\d+)\s+(\d+)\s+\S+\s+\S+\s+\S+\s+(\S+)", line)
        if m:
            first, last = int(m.group(2)), int(m.group(3))
            partitions[m.group(4)] = (first * 512, (last - first + 1) * 512)
    print(layout)
    sizes = dict(SYSTEM_SMALL_PARTITIONS)
    writes = [("super", super_raw)] + [(name, images / file) for name, file in PARTITION_IMAGES.items()]
    for name, image in writes:
        if not image.exists():
            continue
        if name in sizes and image.stat().st_size > sizes[name]:
            sys.exit(f"{image.name} is {image.stat().st_size} bytes, more than the {name} partition holds")
        run("dd", f"if={image}", f"of={raw}", "bs=1M", f"seek={partitions[name][0]}", "oflag=seek_bytes", "conv=notrunc,sparse", "status=none")
    super_raw.unlink()
    out.unlink(missing_ok=True)
    run(shutil.which("qemu-img") or "qemu-img", "convert", "-f", "raw", "-O", "vhdx", "-o", "subformat=dynamic", "-S", "4k", raw, out)
    raw.unlink()
    return command_line_partitions(partitions)


def data_disk(otatools, work, out):
    """Emits an empty dynamic data disk template with the DATA_PARTITIONS."""
    raw = work / "data.raw"
    make_raw_disk(raw, DISK_SIZE)
    sgdisk = shutil.which("sgdisk") or str(otatools / "bin/sgdisk")
    cmd = [sgdisk, "--clear"]
    for number, (name, size) in enumerate(DATA_PARTITIONS, start=1):
        end = f"+{size // 1024}K" if size else "0"
        cmd += [f"--new={number}:0:{end}", f"--change-name={number}:{name}"]
        if name == "misc":
            cmd += [f"--partition-guid={number}:{MISC_UUID}"]
    run(*cmd, str(raw))
    materialize_backup_gpt(raw)
    out.unlink(missing_ok=True)
    run(shutil.which("qemu-img") or "qemu-img", "convert", "-f", "raw", "-O", "vhdx", "-o", "subformat=dynamic", "-S", "4k", raw, out)
    raw.unlink()


# The serial console of a Hyper-V VM: a 16550 UART (ttyS0) on x86_64, a PL011 (ttyAMA0) on arm64.
SERIAL_CONSOLE = {"x86_64": ["console=ttyS0", "8250.nr_uarts=1"], "arm64": ["console=ttyAMA0"]}


def kernel_cmdline(partition_cmdline, hwcomposer=False, arch=DEFAULT_ARCH, camera=False, keymint=False):
    """Returns the kernel command line shared by every DSA guest image of `arch`. With
    `hwcomposer`, the image has DSA's composer in place of Cuttlefish's; with `camera`, DSA's
    camera HAL in place of Cuttlefish's emulated cameras, whose APEX is then not selected; with
    `keymint`, DSA's KeyMint in place of the KeyMint APEX, of which none is then selected."""
    if hwcomposer:
        composer = [f"androidboot.dsa.{key}={value}" for key, value in DISPLAY_BOOTCONFIG.items()]
        apexes = {module: apex for module, apex in VENDOR_APEX_BOOTCONFIG.items()
                  if module != "com.android.hardware.graphics.composer"}
    else:
        composer = [
            # Cuttlefish's composer needs a virtio-gpu card or a goldfish display, and
            # Hyper-V has neither. Without DSA's composer it runs with no display device
            # and composes nothing.
            "androidboot.hardware.hwcomposer.mode=noop",
            "androidboot.hardware.hwcomposer.display_finder_mode=noop",
        ]
        apexes = VENDOR_APEX_BOOTCONFIG
    if camera:
        apexes = {module: apex for module, apex in apexes.items() if module != CAMERA_APEX_MODULE}
    if keymint:
        # apexd activates none of a module's APEXes whose selection is "none".
        apexes = {**apexes, KEYMINT_APEX_MODULE: "none"}
    return " ".join([
        # No audit=1, as on Android devices: SELinux denials reach logd's auditd without it.
        # With it, the kernel also audited every iptables change and BPF program load with
        # their syscall records, and overflowed its queue for auditd before logd started.
        SERIAL_CONSOLE[arch][0], "printk.devkmsg=on", "panic=-1", *SERIAL_CONSOLE[arch][1:],
        "firmware_class.path=/vendor/etc/", "loop.max_part=7", "init=/init", partition_cmdline,
        "androidboot.boot_devices=vmbus", "androidboot.fstab_suffix=dsa",
        "androidboot.slot_suffix=_a", "androidboot.force_normal_boot=1",
        # The host is the guest's bootloader: it checks the image at each boot, removes these
        # words and passes the verified state and the vbmeta digest in the boot's bootconfig.
        # They stay here for a host from before it verified the boot, which passes the command
        # line as it is: without them Android takes the boot as locked, finds no vbmeta digest to
        # compare and cannot mount its partitions, so an image that arrives before the program
        # update would not start.
        *OLD_HOST_BOOT_STATE,
        "androidboot.hardware=cutf_cvm",
        "androidboot.hardware.gltransport=hvsocket",
        "androidboot.hardware.egl=angle",
        "androidboot.hardware.vulkan=ranchu",
        "androidboot.hardware.gralloc=minigbm",
        *composer,
        # The density SurfaceFlinger, and so every app, starts at (dsa-display.rc). The host
        # replaces it with its main monitor's at each boot, as it does display_dpi.
        f"androidboot.lcd_density={DISPLAY_DPI}",
        "androidboot.cpuvulkan.version=0",
        # init_graphics.vendor.rc copies it to ro.opengles.version, which the build.prop files
        # have already claimed with the same value (OPENGLES_VERSION).
        f"androidboot.opengles.version={OPENGLES_VERSION}",
        # The Cuttlefish lights HAL listens on this vsock port for a host client; without
        # one it binds port 0, which only privileged processes may, and aborts. No host
        # client connects; DSA's own ports are 5000-5001, 5555 (adb) and 5566-5567.
        "androidboot.vsock_lights_port=6900",
        # setup_wifi makes wlan0's MAC address from this number and exits without it.
        f"androidboot.wifi_mac_prefix={WIFI_MAC_PREFIX}",
        *(f"androidboot.vendor.apex.{module}={apex}"
          for module, apex in apexes.items()),
    ])


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--major", type=int, required=True)
    parser.add_argument("--keys", type=Path, help="the image signing keys (required to make an image)")
    parser.add_argument("--revision",
                        help="the image's revision, <n> for a stable image or <n>.<m> for a "
                             "pre-release, with n at least inputs.json's; the version that names the "
                             "image follows it. The release workflow passes the next unpublished one")
    parser.add_argument("--next-revision", action="store_true",
                        help="print the revision the next image of --major and --arch on --channel "
                             "gets, given the release tags already published, one per line on "
                             "standard input, and make nothing")
    parser.add_argument("--channel", choices=CHANNELS, default="stable",
                        help="with --next-revision, the release channel the image is made for: "
                             "stable (-<n>, the default), prerelease (-<n>.<m>) or development "
                             "(the next pre-release's -<n>.<m>, which --dev-build follows)")
    parser.add_argument("--dev-build", type=int, metavar="N",
                        help="make development build N: -dev.N follows the revision. The Development "
                             "build workflow passes its run number; such an image is never published")
    parser.add_argument("--inputs", type=Path, default=REPO / ".scratch/aosp-inputs")
    parser.add_argument("--out", type=Path, default=REPO / "dsa/target/image")
    parser.add_argument("--arch", choices=sorted(ARCHES), default=DEFAULT_ARCH,
                        help="the guest architecture: x86_64 (the default) or arm64, which is 64-bit only")
    parser.add_argument("--kernel", type=Path, help="the guest kernel the image boots with (bzImage on "
                        "x86_64, Image on arm64); without it the host's own kernel is used")
    parser.add_argument("--graphics-library", type=Path,
                        help="a libOpenglSystemCommon.so built for the selected guest")
    parser.add_argument("--vulkan-driver", type=Path,
                        help="a vulkan.ranchu.so built for the selected guest")
    parser.add_argument("--channeld", type=Path,
                        help="the guest's control channel daemon (dsa-channeld) built for the guest")
    parser.add_argument("--su-client", type=Path,
                        help="the guest's unprivileged su client built for the guest")
    parser.add_argument("--hwcomposer", type=Path,
                        help="DSA's composer HAL (dsa-hwcomposer) built for the guest; it replaces "
                             "Cuttlefish's, and sends the host each task's frames")
    parser.add_argument("--codec2", type=Path,
                        help="DSA's codec HAL (dsa-codec2) built for the guest; its video decoders "
                             "decode on the host's GPU")
    parser.add_argument("--audio", type=Path,
                        help="DSA's primary audio module (dsa-audio) built for the guest; it plays the "
                             "guest's sound on the host's default output device")
    parser.add_argument("--sensors", type=Path,
                        help="DSA's sensors HAL (dsa-sensors) built for the guest; it replaces "
                             "Cuttlefish's, and shows the host's motion, light and environment sensors")
    parser.add_argument("--camera", type=Path,
                        help="DSA's camera HAL (dsa-camera) built for the guest; it replaces "
                             "Cuttlefish's emulated cameras with the host computer's")
    parser.add_argument("--power-hal", type=Path,
                        help="a folder holding DSA's power and health HALs (dsa-power, dsa-health) built "
                             "for the guest; they replace Cuttlefish's, take the guest's power hints to "
                             "the host and give the guest the host's battery")
    parser.add_argument("--gnss-hal", type=Path,
                        help="DSA's GNSS HAL (dsa-gnss) built for the guest; it replaces Cuttlefish's "
                             "and gives the guest the host computer's location")
    parser.add_argument("--bluetooth-hal", type=Path,
                        help="DSA's Bluetooth HAL (dsa-bluetooth) built for the guest; it lends the "
                             "host computer's Bluetooth to the apps, and brings the Bluetooth features back")
    parser.add_argument("--agent", type=Path,
                        help="the guest agent's APK (DsaAgent), unsigned or signed with any key; "
                        "the image signs it with the platform key")
    parser.add_argument("--default-apps", type=Path,
                        help="the folder of the default apps dsa/apps/apps.py built (each APK with its "
                             "<app>.json record), which the image carries in place of the AOSP apps "
                             "they replace, signed with the image's keys")
    parser.add_argument("--aapt2", type=Path,
                        help="aapt2 from the Android SDK's build-tools, which builds the system screen "
                             "overlays; found under ANDROID_HOME when not given, and without it the image has "
                             "no overlay")
    parser.add_argument("--graphics-dir", type=Path,
                        help="a directory containing guest graphics libraries (vulkan.ranchu.so, libOpenglSystemCommon.so)")
    parser.add_argument("--arm-translation", type=Path,
                        help="an ARM translation package folder (arm-translation.json and system.img) that "
                             "an x86_64 image carries as its default translator, and releases beside it")
    parser.add_argument("--framework", type=Path,
                        help="a folder from the Framework build (framework.json and the files it names): "
                             "SurfaceFlinger, libhwui and libEGL that recover from a GPU device loss, and "
                             "DSA's KeyMint, whose root key comes from the host, built from the image's own "
                             "build for its architecture")
    parser.add_argument("--uncompressed-erofs", action="store_true",
                        help="build the read-only partitions uncompressed, in 4 KiB chunks, so that the "
                             "host's direct-mapped mode maps every file of them from persistent memory "
                             "instead of the guest caching it; the system disk grows by the compression "
                             "it loses")
    parser.add_argument("--dxg-drivers", type=Path,
                        help="an experiment, off by default: a folder of Mesa's Dozen (Vulkan) and d3d12 "
                             "(OpenGL ES) drivers built for the guest (DXG_DRIVER_FILES), which talk to the "
                             "host GPU through /dev/dxg when the host gives the VM a paravirtualized GPU; "
                             "a boot uses them only when the host asks (androidboot.dsa.vulkan=dxg)")
    args = parser.parse_args()
    if args.arm_translation:
        checked_arm_translation(args.arm_translation, args.arch, args.major)

    spec = image_spec(json.loads((HERE / "inputs.json").read_text())["images"], args.major, args.arch)
    if args.next_revision:
        print(next_revision_label(spec, sys.stdin.read().splitlines(), args.channel))
        return
    if args.keys is None:
        parser.error("--keys is required to make an image")
    if args.revision is not None:
        spec = revised(spec, args.revision)
    if args.dev_build is not None:
        spec = as_development_build(spec, args.dev_build)
    use_arch(args.arch)
    framework_payloads = framework_description = None
    if args.framework:
        framework_payloads, framework_description = checked_framework(
            args.framework, spec["build_id"], spec["android_major"], args.arch)
    inputs = args.inputs / f"{spec['build_id']}-{args.arch}"
    target_files = inputs / spec["files"]["target_files"]["name"]
    keys = args.keys.resolve()
    out = args.out / spec["version"]
    work = args.out / f".work-{spec['version']}"
    shutil.rmtree(work, ignore_errors=True)
    work.mkdir(parents=True)
    out.mkdir(parents=True, exist_ok=True)

    otatools = work / "otatools"
    with zipfile.ZipFile(inputs / spec["files"]["otatools"]["name"]) as z:
        z.extractall(otatools)
    for f in (otatools / "bin").iterdir():
        f.chmod(0o755)
    # The tools unpack gigabytes into their temporary folder; keep it inside the work folder.
    temp = work / "tmp"
    temp.mkdir()
    env = dict(os.environ, PATH=f"{otatools / 'bin'}:{os.environ['PATH']}", TMPDIR=str(temp))

    graphics_library = args.graphics_library
    vulkan_driver = args.vulkan_driver
    if args.graphics_dir:
        if not graphics_library and (args.graphics_dir / "libOpenglSystemCommon.so").exists():
            graphics_library = args.graphics_dir / "libOpenglSystemCommon.so"
        if not vulkan_driver and (args.graphics_dir / "vulkan.ranchu.so").exists():
            vulkan_driver = args.graphics_dir / "vulkan.ranchu.so"
    elif graphics_library and not vulkan_driver:
        sibling = graphics_library.parent / "vulkan.ranchu.so"
        if sibling.exists():
            vulkan_driver = sibling

    default_apps_payloads = default_apps_records = None
    if args.default_apps:
        default_apps_payloads, default_apps_records = load_default_apps(
            args.default_apps, f"android{spec['android_major']}")

    framework_overlay = None
    settings_overlay = None
    design_overlays = None
    aapt2 = args.aapt2 or find_aapt2()
    if aapt2:
        framework_res = work / "framework-res.apk"
        with zipfile.ZipFile(target_files) as z:
            framework_res.write_bytes(z.read(FRAMEWORK_RES))
            tables = system_overlay_targets(z, otatools, work, env, replaced=default_apps_payloads)
        framework_overlay, settings_overlay, design_overlays = build_system_overlays(
            aapt2, framework_res, work, tables)
    else:
        print("no aapt2, so the image has none of the system screen overlays", flush=True)

    modified = work / "modified.zip"
    modify(target_files, modified, graphics_library=graphics_library, vulkan_driver=vulkan_driver,
           otatools=otatools, channeld=args.channeld, agent=args.agent, hwcomposer=args.hwcomposer,
           framework_overlay=framework_overlay, settings_overlay=settings_overlay, power_hal=args.power_hal,
           codec2=args.codec2, audio=args.audio, gnss_hal=args.gnss_hal, bluetooth_hal=args.bluetooth_hal,
           sensors=args.sensors, camera=args.camera, arm_translation=args.arm_translation,
           framework=framework_payloads, overlays=design_overlays, su_client=args.su_client,
           arch=args.arch, uncompressed_erofs=args.uncompressed_erofs,
           dxg_drivers=args.dxg_drivers, default_apps_payloads=default_apps_payloads)

    signed = work / "signed.zip"
    # It runs where AOSP's certificates sit at the paths apkcerts.txt names, so every path
    # passed to it is absolute.
    aosp_root = aosp_test_certificates(otatools, work / "aosp-certificates", modified)
    run(otatools.resolve() / "bin/sign_target_files_apks", "-p", otatools.resolve(),
        *key_arguments(modified, str(Path(keys).resolve())), modified.resolve(), signed.resolve(),
        env=env, cwd=aosp_root)
    modified.unlink()
    # Signing packs the permission APEX once more as it signs the apps in it; what it packed
    # must still carry the edit.
    problems = permission_controller_problems(signed, otatools, work, env)
    if problems:
        raise ValueError("; ".join(problems))
    compile_apps(signed, inputs / spec["files"]["dexpreopt_tools"]["name"], otatools, work, env,
                 profiles=services_profiles(spec, inputs), published=target_files)
    run(otatools / "bin/add_img_to_target_files", "-p", otatools, "-a", signed, env=env)
    problems = built_image_problems(signed, otatools, work, env)
    if problems:
        raise ValueError("; ".join(problems))

    images = work / "images"
    with zipfile.ZipFile(signed) as z:
        for name in z.namelist():
            if name.startswith("IMAGES/") and name[len("IMAGES/"):] in {"super.img", *PARTITION_IMAGES.values()}:
                z.extract(name, work)
    (work / "IMAGES").rename(images)
    if not (images / "super.img").exists():
        run(otatools / "bin/build_super_image", "-p", otatools, signed, images / "super.img", env=env)

    notice_name = None
    with zipfile.ZipFile(signed) as z:
        for candidate in [
            "SYSTEM/etc/NOTICE.xml.gz",
            "SYSTEM/etc/NOTICE.html.gz",
            "META/NOTICE.xml.gz",
        ]:
            if candidate in z.namelist():
                notice_name = Path(candidate).name
                with open(out / notice_name, "wb") as f:
                    f.write(z.read(candidate))
                break

    ramdisk(signed, otatools, work, out / "initrd.img")
    partition_cmdline = system_disk(images, otatools, work, out / "system.vhdx")
    data_disk(otatools, work, out / "data.vhdx")
    files = ["system.vhdx", "data.vhdx", "initrd.img"]
    if notice_name:
        files.append(notice_name)
    kernel = kernel_name(args.arch)
    for name in {a["kernel"] for a in ARCHES.values()}:
        (out / name).unlink(missing_ok=True)
    if args.kernel:
        with open(args.kernel, "rb") as f:
            found = kernel_format(f.read(0x1000))
        if found != args.arch:
            raise SystemExit(f"{args.kernel} is not a kernel for {args.arch} (its header says {found or 'neither'})")
        shutil.copy(args.kernel, out / kernel)
        files.append(kernel)

    cmdline = kernel_cmdline(partition_cmdline, hwcomposer=args.hwcomposer is not None, arch=args.arch,
                             camera=args.camera is not None,
                             keymint=framework_payloads is not None and framework_has_keymint(framework_payloads))
    manifest = {
        "version": spec["version"],
        "android_major": spec["android_major"],
        "arch": args.arch,
        # Orders images of one Android version: a new AOSP build, or a new revision of
        # DSA's image of the same build (a fix to how the image is made), is newer.
        "build": int(spec["build_id"]) * 100 + spec.get("revision", 1),
        "source": {"branch": spec["branch"], "target": spec["target"], "arch": args.arch, "build_id": spec["build_id"], "revision": spec.get("revision", 1), "security_patch": spec["security_patch"]},
        "kernel_cmdline": cmdline,
        # What the host needs to compose a fingerprint from a device identity the user chose.
        "identity": image_identity(zipfile.ZipFile(signed).read("SYSTEM/build.prop").decode()),
        "files": {name: {"size": (out / name).stat().st_size, "sha256": sha256(out / name)} for name in files},
        # What the host's direct-mapped mode boots with: the mount table it names, and whether
        # the read-only partitions are uncompressed, so that every file of them is mapped.
        "direct_mapped": direct_mapped_entry(args.uncompressed_erofs),
    }
    (out / ARM_TRANSLATION_ZIP).unlink(missing_ok=True)
    if args.arm_translation:
        manifest["arm_translation"] = default_arm_translation(args.arm_translation, args.arch, out,
                                                              args.major)
    if framework_description is not None:
        manifest["framework"] = framework_entry(framework_description, framework_payloads)
    if args.dxg_drivers:
        # The boot arguments the image answers, for a host deciding whether to ask.
        manifest["dxg"] = DXG_MANIFEST
    if default_apps_records is not None:
        # What each default app was built from, which check-image.py compares with dsa/apps.
        manifest["default_apps"] = default_apps_records
    (out / "image.json").write_text(json.dumps(manifest, indent=2) + "\n")
    sign_manifest(out, keys)
    shutil.copy(signed, out / "signed-target_files.zip")
    shutil.rmtree(work)
    print(json.dumps(manifest, indent=2))


if __name__ == "__main__":
    sys.exit(main())
