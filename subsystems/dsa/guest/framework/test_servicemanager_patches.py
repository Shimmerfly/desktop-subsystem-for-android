"""Tests for the frameworks/native patches to servicemanager, which keeps the list of Android's
services (SYSTEM/bin/servicemanager in the image).

0038: servicemanager woke every five seconds to read how many clients each service has, for the
services that end when their last client goes. It does that now only while such a service has a
client.

0039: credstore, the identity HAL and the boot HAL run only while they are used: servicemanager
has init end them when the system server says that the device rests (frameworks/base 0038) and
nobody holds them, and start one when somebody asks for it.

0040: gatekeeperd is one more, which starts with the screen. The system server lets go of it when
the device rests (frameworks/base 0040).

0041: cameraserver and the camera HAL are two more, which start with the screen, the HAL first. The
system server lets go of cameraserver when the device rests (frameworks/base 0041), and native
code waits for it (frameworks/av 0041).

0076: cameraserver no longer starts with the screen: the system server asks for it as an app that may use
a camera is opened (frameworks/base 0076).

0077: gatekeeperd no longer starts with the screen either: the system server asks for it as the user is asked
to confirm who they are (frameworks/base 0077).

0060: mediaserver, media.swcodec and dsa-codec2 are three more, which start with the screen. The
system server says again that the device rests when an app's process has ended (frameworks/base
0060). Whether the patches apply to the pinned source is checked by
.github/scripts/framework/check-patches.sh in the framework build; these tests check what they
change."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
VERSIONS = ("android16", "android17")
MAIN = "cmds/servicemanager/main.cpp"
SOURCE = "cmds/servicemanager/ServiceManager.cpp"
HEADER = "cmds/servicemanager/ServiceManager.h"
POWER = "services/core/java/com/android/server/power/PowerManagerService.java"
ON_CALL = "services/core/java/com/android/server/DsaOnCallServices.java"
LOCK = "services/core/java/com/android/server/locksettings/LockSettingsService.java"
BIOMETRICS = "services/core/java/com/android/server/biometrics/BiometricService.java"
GATEKEEPER = "keystore/java/android/security/GateKeeper.java"
ACTIVITIES = "services/core/java/com/android/server/am/ActivityManagerService.java"
CAMERA_PROXY = "services/core/java/com/android/server/camera/CameraServiceProxy.java"
CAMERA_MANAGER = "core/java/android/hardware/camera2/CameraManager.java"
LAUNCHES = "services/core/java/com/android/server/wm/ActivityMetricsLogger.java"
STATUS_BAR = "services/core/java/com/android/server/statusbar/StatusBarManagerService.java"
CAMERA_NDK = "camera/ndk/impl/ACameraManager.cpp"
CREDENTIALS = "identity/java/android/security/identity/CredstoreIdentityCredentialStore.java"


def patch(android, number, project="frameworks/native"):
    found = list((HERE / "patches" / project / android).glob(f"{number}-*.patch"))
    assert len(found) == 1, f"{android} {number}"
    return found[0].read_text(encoding="utf-8").replace("\r\n", "\n")


def changed(text, marker):
    """The lines the diff adds ("+") or removes ("-"), without the marker, by file."""
    files = {}
    path = None
    for line in text.splitlines():
        if line.startswith("+++ b/"):
            path = line[len("+++ b/"):]
        elif line.startswith("--- a/"):
            path = None if marker == "+" else line[len("--- a/"):]
        elif path and line.startswith(marker):
            files.setdefault(path, []).append(line[1:])
    return {name: "\n".join(lines) for name, lines in files.items()}


class SleepingServicemanagerTests(unittest.TestCase):
    def test_nfr1_only_servicemanager_changes_and_alike_on_both_releases(self):
        self.assertEqual(changed(patch("android16", "0038"), "+"), changed(patch("android17", "0038"), "+"))
        self.assertEqual(set(changed(patch("android17", "0038"), "+")), {MAIN, SOURCE, HEADER})

    def test_nfr1_the_timer_rings_once_and_is_set_again_only_for_a_service_in_use(self):
        for android in VERSIONS:
            text = patch(android, "0038")
            added = changed(text, "+")[MAIN]
            interval = text[text.index(".it_interval"):text.index(".it_value")]
            self.assertIn("+                .tv_sec = 0,", interval, android)
            self.assertIn("if (mWatching || !mManager->hasClientsToWatch()) return;", added, android)
            # After the counts are read, it is set again only if a service still has a client.
            self.assertRegex(text, r"\+        mWatching = false;\n         mManager->handleClientCallbacks\(\);\n"
                                   r"\+        watchClients\(\);", android)

    def test_nfr1_a_service_that_gets_its_first_client_is_watched_at_once(self):
        # Every way to a client goes through what servicemanager is asked, so it looks after that.
        for android in VERSIONS:
            text = patch(android, "0038")
            self.assertRegex(text, r"handlePolledCommands\(\);\n\+        if \(mHandled\) mHandled\(\);", android)
            self.assertIn("setHandled([cb] { cb->watchClients(); });", changed(text, "+")[MAIN], android)
            source = changed(text, "+")[SOURCE]
            self.assertIn("it->second.hasClients || it->second.guaranteeClient", source, android)

    def test_nfr1_a_lazy_service_hears_of_its_last_client_as_soon_as_before(self):
        for android in VERSIONS:
            # The counts are read five seconds after it is set, as before: of the timer's two
            # values only the one that made it ring again and again is gone.
            text = patch(android, "0038")
            removed = changed(text, "-")[MAIN]
            self.assertEqual(re.findall(r"tv_sec = \d+", removed), ["tv_sec = 5"], android)
            self.assertNotIn("it_value", removed, android)


class OnCallServicesTests(unittest.TestCase):
    # What each registers, its name in init's scripts, and who holds it while it runs.
    SERVICES = [
        ("android.security.identity", "credstore", None),
        ("android.hardware.identity.IIdentityCredentialStore/default", "vendor.identity-remote",
         "android.security.identity"),
        ("android.hardware.boot.IBootControl/default", "vendor.boot-default", None),
    ]

    def _source(self, android):
        return changed(patch(android, "0039"), "+")[SOURCE]

    def test_nfr1_both_releases_get_the_same_change(self):
        for number, project in (("0039", "frameworks/native"), ("0038", "frameworks/base")):
            self.assertEqual(changed(patch("android16", number, project), "+"),
                             changed(patch("android17", number, project), "+"), number)

    def test_nfr1_the_services_that_run_while_they_are_used_name_a_holder_before_what_it_holds(self):
        for android in VERSIONS:
            table = self._source(android)
            table = table[table.index("kOnCallServices[] = {"):]
            table = table[:table.index("};")]
            rows = re.findall(r'\{"([^"]+)",\s*"([^"]+)",\s*(nullptr|"[^"]+")\}', table)
            found = [(name, init, None if held == "nullptr" else held.strip('"')) for name, init, held in rows]
            self.assertEqual(found, self.SERVICES, android)
            names = [name for name, _, _ in found]
            for at, (_, _, held) in enumerate(found):
                self.assertTrue(held is None or held in names[:at], android)

    def test_nfr1_a_service_ends_only_when_nobody_but_servicemanager_holds_it(self):
        for android in VERSIONS:
            source = self._source(android)
            self.assertIn("const ssize_t known = holderEnds ? 2 : 1;", source, android)
            # A kernel that does not say how many hold it is taken as somebody does.
            self.assertIn("if (count < 0 || count > known) {", source, android)
            self.assertIn('SetProperty("ctl.stop"', source, android)

    def test_nfr1_only_the_system_server_says_that_the_device_rests(self):
        for android in VERSIONS:
            source = self._source(android)
            self.assertIn('sid != "u:r:system_server:s0") return PERMISSION_DENIED;', source, android)
            code = re.search(r"kDsaDeviceRests = (0x[0-9a-f]+);", changed(patch(android, "0039"), "+")[HEADER])
            sent = re.search(r"DSA_DEVICE_RESTS = (0x[0-9a-f]+);",
                             changed(patch(android, "0038", "frameworks/base"), "+")[POWER])
            self.assertEqual(code[1], sent[1], android)

    def test_nfr1_a_service_asked_for_while_it_ends_is_started_when_it_has(self):
        for android in VERSIONS:
            text = patch(android, "0039")
            source = self._source(android)
            # Nobody is given one that is ending, neither at once nor by a notice.
            self.assertEqual(source.count("!it->second.isEnding()"), 2, android)
            self.assertIn("mStartOnceEnded.insert(name);", source, android)
            self.assertRegex(text, r"\+            if \(mStartOnceEnded\.erase\(it->first\) > 0\) "
                                   r"startNow\.push_back\(it->first\);\n             it = mNameToService\.erase",
                             android)

    def test_nfr1_the_device_rests_when_the_screen_goes_off_and_when_a_wake_in_doze_ends(self):
        for android in VERSIONS:
            text = patch(android, "0038", "frameworks/base")
            self.assertRegex(text, r"mHoldingDisplaySuspendBlocker = false;\n\+            if \(mBootCompleted\) \{\n"
                                   r"\+                dsaTellThatTheDeviceRests\(\);", android)
            self.assertRegex(text, r"dsaTellAgentDozeWakeEnded\(\);\n\+                dsaTellThatTheDeviceRests\(\);",
                             android)
            self.assertIn("IBinder.FLAG_ONEWAY", changed(text, "+")[POWER], android)

    def test_nfr1_an_app_waits_for_credstore_and_holds_it_while_it_uses_it(self):
        for android in VERSIONS:
            added = changed(patch(android, "0038", "frameworks/base"), "+")[CREDENTIALS]
            self.assertIn('ServiceManager.waitForService("android.security.identity")', added, android)
            self.assertIn("mStoreFactory = storeFactory;", added, android)


class GatekeeperTests(unittest.TestCase):
    def test_nfr1_servicemanager_hears_when_the_screen_goes_on(self):
        for android in VERSIONS:
            source = changed(patch(android, "0040"), "+")[SOURCE]
            self.assertIn('{"android.service.gatekeeper.IGateKeeperService", "gatekeeperd", nullptr, true},',
                          source, android)
            self.assertIn("if (onCall.withScreen) startOnCallService(onCall.name);", source, android)
            base = patch(android, "0040", "frameworks/base")
            self.assertRegex(base, r"mHoldingDisplaySuspendBlocker = true;\n\+            if \(mBootCompleted\) \{\n"
                                   r"\+                DsaOnCallServices\.screenOn\(\);", android)
            # Both sides use the same codes.
            told = changed(base, "+")[ON_CALL]
            for name, number in (("kDsaDeviceRests", "0039"), ("kDsaScreenOn", "0040")):
                code = re.search(name + r" = (0x[0-9a-f]+);", changed(patch(android, number), "+")[HEADER])
                self.assertIn(f"= {code[1]};", told, android)

    def test_nfr4_the_screen_does_not_start_gatekeeperd(self):
        self.assertEqual(changed(patch("android16", "0077"), "+"), changed(patch("android17", "0077"), "+"))
        for android in VERSIONS:
            text = patch(android, "0077")
            line = '{"android.service.gatekeeper.IGateKeeperService", "gatekeeperd", nullptr, '
            self.assertEqual(changed(text, "-"), {SOURCE: changed(text, "-")[SOURCE]}, android)
            self.assertEqual(changed(text, "-")[SOURCE].strip(), line + "true},", android)
            self.assertEqual(changed(text, "+")[SOURCE].strip(), line + "false},", android)

    def test_fr35_gatekeeperd_starts_as_the_user_is_asked_to_confirm(self):
        for android in VERSIONS:
            text = patch(android, "0077", "frameworks/base")
            files = changed(text, "+")
            self.assertEqual(set(files), {ON_CALL, LOCK, STATUS_BAR}, android)
            # The dialog is asked for by the biometric service and by the confirmation of the credential,
            # and only a caller that may ask for it has gatekeeperd started.
            self.assertRegex(text, r" +enforceValidCallingUser\(\);\n\+[^\n]+\n"
                                   r"\+ +DsaOnCallServices\.credentialMayBeChecked\(\);", android)
            self.assertIn("BackgroundThread.getHandler().post(starter)", files[ON_CALL], android)
            self.assertIn("mLockSettingsService::dsaStartGateKeeperService);", files[LOCK], android)
            self.assertIn("if (ServiceManager.getService(Context.GATEKEEPER_SERVICE) != null) getGateKeeperService();",
                          files[LOCK], android)
            for path, added in files.items():
                self.assertNotRegex(added, r"waitForService|postDelayed|sleep\(", path)

    def test_nfr1_the_system_server_lets_go_of_gatekeeperd_before_it_says_that_the_device_rests(self):
        for android in VERSIONS:
            files = changed(patch(android, "0040", "frameworks/base"), "+")
            told = files[ON_CALL]
            self.assertLess(told.index("holder.getAsBoolean()"), told.index("waitForReferences();"), android)
            self.assertLess(told.index("waitForReferences();"), told.index("tell(DEVICE_RESTS);"), android)
            self.assertIn("DsaOnCallServices.addHolder(mLockSettingsService::dsaLetGoOfGateKeeperService);",
                          files[LOCK], android)
            # The biometric service keeps none.
            removed = changed(patch(android, "0040", "frameworks/base"), "-")[BIOMETRICS]
            self.assertIn("IGateKeeperService mGateKeeper;", removed, android)

    def test_fr35_the_screen_lock_waits_for_gatekeeperd_when_it_does_not_run(self):
        for android in VERSIONS:
            files = changed(patch(android, "0040", "frameworks/base"), "+")
            self.assertIn("ServiceManager.waitForService(Context.GATEKEEPER_SERVICE)", files[GATEKEEPER], android)
        # Android 17 took the field as it was in one place.
        files = changed(patch("android17", "0040", "frameworks/base"), "-")
        self.assertRegex(files[LOCK], r"(?m)^ +mGateKeeperService,$")


class ClearKeyTests(unittest.TestCase):
    def test_nfr1_the_clearkey_hal_runs_only_while_it_is_used(self):
        self.assertEqual(changed(patch("android16", "0043"), "+"), changed(patch("android17", "0043"), "+"))
        for android in VERSIONS:
            text = patch(android, "0043")
            self.assertEqual(set(changed(text, "+")), {SOURCE}, android)
            self.assertIn('{"android.hardware.drm.IDrmFactory/clearkey", "vendor.drm-clearkey-service", nullptr, '
                          'false},', changed(text, "+")[SOURCE], android)
            self.assertNotIn(SOURCE, changed(text, "-"), android)


class MediaTests(unittest.TestCase):
    def _source(self, android):
        return changed(patch(android, "0060"), "+")[SOURCE]

    def test_nfr1_mediaserver_and_the_codecs_start_with_the_screen(self):
        self.assertEqual(changed(patch("android16", "0060"), "+"), changed(patch("android17", "0060"), "+"))
        for android in VERSIONS:
            source = self._source(android)
            for name, program in (("media.player", "media"),
                                  ("android.hardware.media.c2.IComponentStore/software", "media.swcodec"),
                                  ("android.hardware.media.c2.IComponentStore/default", "vendor.dsa-codec2")):
                self.assertIn(f'{{"{name}", "{program}", nullptr, true}},', source, android)
        rc = (HERE.parent / "codec2/dsa-codec2.rc").read_text()
        self.assertRegex(rc, r"(?m)^service vendor\.dsa-codec2 /vendor/bin/hw/dsa-codec2$")

    def test_nfr1_whoever_asks_for_any_name_of_mediaserver_has_it_started(self):
        # A name without a line is taken for one of AOSP's lazy services, which nobody declares,
        # and an app that waits for it would wait for good.
        for android in VERSIONS:
            source = self._source(android)
            for name in ("media.resource_manager", "media.resource_observer"):
                self.assertIn(f'{{"{name}", "media", nullptr, false}},', source, android)
            # It ends once, however many names it has: a second stop could end the next one.
            self.assertIn("if (!isFirstOfItsProgram(onCall)) continue;", source, android)

    def test_nfr1_a_check_for_the_list_of_codecs_starts_mediaserver(self):
        for android in VERSIONS:
            self.assertIn('tryGetService(name, name == "media.player");', self._source(android), android)

    def test_nfr1_what_only_mediaserver_held_ends_when_it_has(self):
        for android in VERSIONS:
            source = self._source(android)
            self.assertIn("onCallDied |= findOnCallService(it->first) != nullptr;", source, android)
            self.assertIn("if (onCallDied && mDeviceRests) restOnCallServices();", source, android)
            self.assertIn("mDeviceRests = code == kDsaDeviceRests;", source, android)

    def test_nfr1_the_extractor_whose_use_is_not_seen_is_never_ended(self):
        for android in VERSIONS:
            self.assertNotIn("media.extractor", self._source(android), android)

    def test_nfr1_the_rest_is_told_again_when_a_process_has_ended_and_never_with_the_screen_on(self):
        self.assertEqual(changed(patch("android16", "0060", "frameworks/base"), "+"),
                         changed(patch("android17", "0060", "frameworks/base"), "+"))
        for android in VERSIONS:
            files = changed(patch(android, "0060", "frameworks/base"), "+")
            self.assertRegex(files[ACTIVITIES], r"if \(fromBinderDied\) \{\n[^\n]+\n +DsaOnCallServices\.processDied\(\);")
            told = files[ON_CALL]
            self.assertIn("if (!sResting) return;", told, android)
            self.assertIn("if (sResting) tell(DEVICE_RESTS);", told, android)
            # Processes that end together are told once, and nothing waits on a clock.
            self.assertIn("handler.removeCallbacks(sTellAgain);", told, android)
            self.assertNotIn("postDelayed", told, android)


class CameraTests(unittest.TestCase):
    def test_nfr1_the_camera_hal_starts_before_cameraserver(self):
        for android in VERSIONS:
            source = changed(patch(android, "0041"), "+")[SOURCE]
            self.assertIn('{"media.camera", "cameraserver", nullptr, true},', source, android)
            self.assertIn('{"android.hardware.camera.provider.ICameraProvider/internal/0", "vendor.dsa-camera",',
                          source, android)
            start = source.index("startOnCallService(held->name);\n            return;")
            self.assertGreater(start, source.index("other.heldBy != name"), android)
            self.assertIn("mStartOnceHeldAnswers.erase(holder) > 0", source, android)
        rc = (HERE.parent / "camera/dsa-camera.rc").read_text()
        self.assertRegex(rc, r"(?m)^service vendor\.dsa-camera /vendor/bin/hw/dsa-camera$")

    def test_nfr4_the_screen_does_not_start_cameraserver(self):
        """An app that has no use for a camera opened beside the start of two programs."""
        self.assertEqual(changed(patch("android16", "0076"), "+"), changed(patch("android17", "0076"), "+"))
        for android in VERSIONS:
            text = patch(android, "0076")
            self.assertEqual(set(changed(text, "+")), {SOURCE}, android)
            self.assertIn('{"media.camera", "cameraserver", nullptr, true},', changed(text, "-")[SOURCE], android)
            self.assertIn('{"media.camera", "cameraserver", nullptr, false},', changed(text, "+")[SOURCE], android)

    def test_nfr4_cameraserver_starts_beside_an_app_that_may_use_a_camera(self):
        for android in VERSIONS:
            files = changed(patch(android, "0076", "frameworks/base"), "+")
            self.assertEqual(set(files), {CAMERA_PROXY, LAUNCHES}, android)
            self.assertIn("camera.dsaActivityLaunched(launchedActivity.getUid(), launchedActivity.intent);",
                          files[LAUNCHES], android)
            proxy = files[CAMERA_PROXY]
            # The launch holds the window manager's lock: everything is done on the proxy's own thread.
            called = proxy[proxy.index("public void dsaActivityLaunched("):proxy.index("private boolean dsaMayUseCamera(")]
            self.assertRegex(called, r"\{\n +mHandler\.post\(\(\) -> \{\n +if \(!dsaMayUseCamera\(uid, intent\)\) return;")
            self.assertIn("getCameraServiceRawLocked();", called, android)
            # Either the app has the permission, or the user is being asked for it.
            asked = proxy[proxy.index("private boolean dsaMayUseCamera("):]
            self.assertIn("mContext.checkPermission(Manifest.permission.CAMERA, /*pid*/ -1, uid)", asked, android)
            self.assertIn("PackageManager.ACTION_REQUEST_PERMISSIONS.equals(intent.getAction())", asked, android)
            self.assertIn("Arrays.asList(asked).contains(Manifest.permission.CAMERA)", asked, android)
            self.assertNotRegex(proxy, r"waitForService|postDelayed|sleep\(", android)

    def test_nfr1_the_camera_hal_does_not_end_while_cameraserver_runs(self):
        for android in VERSIONS:
            source = changed(patch(android, "0041"), "+")[SOURCE]
            self.assertIn("onCall.heldBy != nullptr && mNameToService.count(onCall.heldBy) > 0", source, android)

    def test_nfr1_the_system_server_keeps_cameraserver_only_while_a_camera_is_open(self):
        for android in VERSIONS:
            files = changed(patch(android, "0041", "frameworks/base"), "+")
            self.assertIn("DsaOnCallServices.addHolder(this::dsaLetGoOfCameraService);", files[CAMERA_PROXY], android)
            self.assertIn("if (!mActiveCameraUsage.isEmpty()) return false;", files[CAMERA_PROXY], android)
            self.assertIn("mDeviceStatus.containsValue(ICameraServiceListener.STATUS_NOT_AVAILABLE)",
                          files[CAMERA_MANAGER], android)
            # Whoever gets the service again has the callbacks hear of it.
            self.assertEqual(files[CAMERA_PROXY].count("mHandler.post(CameraManager::dsaTakeCameraServiceAgain);"),
                             2, android)

    def test_nfr1_an_app_waits_for_cameraserver_and_the_system_server_does_not(self):
        for android in VERSIONS:
            manager = changed(patch(android, "0041", "frameworks/base"), "+")[CAMERA_MANAGER]
            self.assertRegex(manager, r"ActivityThread\.isSystem\(\)\n"
                                      r" +\? ServiceManager\.getService\(CAMERA_SERVICE_BINDER_NAME\)\n"
                                      r" +: ServiceManager\.waitForService\(CAMERA_SERVICE_BINDER_NAME\);", android)
            native = patch(android, "0041", "frameworks/av")
            self.assertIn("waitForService(String16(kCameraServiceName))", changed(native, "+")[CAMERA_NDK], android)
            self.assertIn("checkService(String16(kCameraServiceName))", changed(native, "-")[CAMERA_NDK], android)


if __name__ == "__main__":
    unittest.main()
