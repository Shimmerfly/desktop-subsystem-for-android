"""Tests for framework patch 0027 (services.jar), which tells the guest's agent when a window holds
pointer capture.

An app's view asks for pointer capture (View.requestPointerCapture) to read the mouse's own
motion. The input dispatcher grants or ignores the request natively and drops capture natively
when the focus changes, without telling Java, so the host could never hide and hold its pointer
for the app. The patch keeps capture in InputManagerService as the dispatcher does and tells the
agent each change with a broadcast only the agent can receive. Whether the patch applies to the
pinned source is checked by .github/scripts/framework/check-patches.sh in the framework build;
these tests check what it changes, for every Android release DSA ships, and that the agent
listens for what the patch sends."""

import json
import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
BASE = HERE / "patches/frameworks/base"
INPUT = "services/core/java/com/android/server/input/InputManagerService.java"
AGENT = "dsa/guest/agent/src/main/kotlin/io/github/thisisthepy/dsa/agent"
RECEIVER = f"{AGENT}/platform/AndroidPointerCapture.kt"
MANIFEST = "dsa/guest/agent/src/main/AndroidManifest.xml"

ACTION = "io.github.thisisthepy.dsa.agent.action.POINTER_CAPTURE"

# What the patch calls and changes, each read in the pinned sources of both releases (16:
# 45034f06, 17: 94b4c163): InputManagerService.requestPointerCapture(IBinder, int), its native
# callback notifyFocusChanged(IBinder, IBinder), setFocusedDisplay(int) and
# setDisplayEligibilityForPointerCapture(int, boolean); View.POINTER_CAPTURE_MODE_UNCAPTURED;
# the service's own mHandler and mContext; Context.sendBroadcastAsUser(Intent, UserHandle,
# String); Bundle.putBinder.
USES = [
    "mNative.requestPointerCapture(inputChannelToken, mode);",
    "View.POINTER_CAPTURE_MODE_UNCAPTURED",
    "mHandler.post(",
    "mContext.sendBroadcastAsUser(intent, UserHandle.ALL,",
    "Manifest.permission.INJECT_EVENTS",
    'window.putBinder("token", token);',
    "Binder.clearCallingIdentity()",
    "Binder.getCallingUid()",
]


def versions():
    """Every Android release DSA ships an image of, as dsa/android-versions.json lists them."""
    majors = json.loads((REPO / "dsa/android-versions.json").read_text(encoding="utf-8"))["supported_majors"]
    return [f"android{major}" for major in majors]


def patch(android, number):
    found = list((BASE / android).glob(f"{number}-*.patch"))
    assert len(found) == 1, (android, number)
    return found[0].read_text(encoding="utf-8").replace("\r\n", "\n")


def added(text):
    return [line[1:] for line in text.splitlines() if line.startswith("+") and not line.startswith("+++")]


def removed(text):
    return [line[1:] for line in text.splitlines() if line.startswith("-") and not line.startswith("---")]


class PointerCapturePatchTests(unittest.TestCase):
    def test_fr5_pointer_capture_reaches_the_agent(self):
        for android in versions():
            with self.subTest(android=android):
                text = patch(android, "0027")
                files = sorted({line[len("+++ b/"):] for line in text.splitlines() if line.startswith("+++ b/")})
                self.assertEqual([INPUT], files)
                body = "\n".join(added(text))
                for use in USES:
                    self.assertIn(use, body)
                # Only the agent hears it: its package, by name, and a permission no app holds.
                self.assertIn(f'"{ACTION}"', body)
                self.assertIn('.setPackage(DSA_AGENT_PACKAGE)', body)
                self.assertIn('DSA_AGENT_PACKAGE = "io.github.thisisthepy.dsa.agent"', body)
                # Every request still reaches the native side; nothing of Android's is taken out
                # but the one call the patch wraps.
                self.assertEqual(["        mNative.requestPointerCapture(inputChannelToken, mode);"],
                                 [line for line in removed(text) if line.strip()])

    def test_fr5_the_patch_keeps_capture_as_the_dispatcher_does(self):
        for android in versions():
            with self.subTest(android=android):
                text = patch(android, "0027")
                body = "\n".join(added(text))
                # Granted only to the focused window, for a mode other than the one in effect.
                self.assertIn("if (!Objects.equals(token, mDsaFocusedToken) || mode == mDsaCaptureMode) {", body)
                # Enabled only on a display that may have capture.
                self.assertIn("mDsaCaptureIneligibleDisplays.contains(mDsaFocusedDisplay)", body)
                # Every focus change the dispatcher reports ends it, and the agent hears so.
                self.assertRegex(text, r"\n     private void notifyFocusChanged\(IBinder oldToken, IBinder newToken\) \{\n\+        dsaFocusChanged\(newToken\);\n")
                self.assertRegex(body, r"if \(lost != null\) \{\s+dsaTellAgentPointerCapture\(lost, false, uid\);")
                # The request is passed on and kept under one lock.
                self.assertRegex(body, r"synchronized \(mDsaCaptureLock\) \{\s+mNative.requestPointerCapture\(inputChannelToken, mode\);")

    def test_fr5_the_agent_listens_for_what_the_patch_sends(self):
        receiver = (REPO / RECEIVER).read_text(encoding="utf-8")
        self.assertIn(f'"{ACTION}"', receiver)
        for extra in ('"captured"', '"uid"', '"window"', '"token"'):
            self.assertIn(extra, receiver)
        # Registered for the system's broadcast alone: not exported, and the sender must hold the
        # permission the patch also asks of the receiver.
        # The SDK hides INJECT_EVENTS' constant, so the agent names the permission itself.
        self.assertIn('private const val INJECT_EVENTS = "android.permission.INJECT_EVENTS"', receiver)
        self.assertRegex(receiver, r"registerReceiver\(\s*receiver,\s*IntentFilter\(ACTION\),\s*"
                                   r"INJECT_EVENTS,\s*null,\s*Context\.RECEIVER_NOT_EXPORTED,?\s*\)")
        manifest = (REPO / MANIFEST).read_text(encoding="utf-8")
        self.assertIn('<uses-permission android:name="android.permission.INJECT_EVENTS" />', manifest)
        # The agent releases a capture through InputManager.requestPointerCapture(IBinder, int),
        # with UNCAPTURED (0 in android.os.PointerCaptureMode of both releases).
        self.assertRegex(receiver, r'getMethod\(\s*"requestPointerCapture",\s*IBinder::class.java,\s*Int::class.javaPrimitiveType')
        self.assertTrue(re.search(r"UNCAPTURED\s*=\s*0", receiver))


if __name__ == "__main__":
    unittest.main()
