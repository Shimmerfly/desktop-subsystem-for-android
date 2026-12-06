"""Tests for framework patch 0028 (services.jar), which keeps the guest's mouse as the device of
the captured mouse events the agent injects.

While a window holds pointer capture the agent injects the host's mouse as the input reader
reports a captured mouse (SOURCE_MOUSE_RELATIVE). The input dispatcher counts every injected
event as the virtual keyboard's (device -1) unless it comes filtered, so MotionEvent.getDevice()
of a captured event was a keyboard, where on Android it is the mouse. The agent names "DSA
mouse", the uinput mouse the control daemon makes, as the device of every captured event, and the
patch injects such an event filtered, applying the policy a filtered event skips as the native
side does. Whether the patch applies to the pinned source is checked by
.github/scripts/framework/check-patches.sh in the framework build; these tests check what it
changes, for every Android release DSA ships, and the names it uses, read at the frameworks/base
commits the images are built from."""

import json
import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
BASE = HERE / "patches/frameworks/base"
INPUT = "services/core/java/com/android/server/input/InputManagerService.java"
MOUSE_SOURCE = "dsa/guest/channeld/src/guest_mouse.rs"
INJECTOR = "dsa/guest/agent/src/main/kotlin/io/github/thisisthepy/dsa/agent/platform/AndroidInputInjector.kt"
CAPTURE = "dsa/guest/agent/src/main/kotlin/io/github/thisisthepy/dsa/agent/input/PointerCapture.kt"

# What the patch calls, each read in the pinned sources of both releases (16: 45034f06,
# 17: 94b4c163): InputManagerService.getInputDevice(int) and the dsaDisplayInteractive(int) the
# keyboard's patch adds; WindowManagerPolicyConstants' FLAG_FILTERED 0x04000000, FLAG_INTERACTIVE
# 0x20000000 and FLAG_PASS_TO_USER 0x40000000; InputDevice.SOURCE_MOUSE,
# InputDevice.SOURCE_MOUSE_RELATIVE, isVirtual() and supportsSource(int);
# InputEvent.isFromSource(int). The reader lists a mouse with SOURCE_MOUSE_RELATIVE while capture
# is held (CursorInputMapper::configureOnPointerCapture, frameworks/native ae266dcb and fcbde2bc).
USES = [
    "getInputDevice(motion.getDeviceId())",
    "dsaDisplayInteractive(displayId)",
    "WindowManagerPolicy.FLAG_FILTERED",
    "WindowManagerPolicy.FLAG_INTERACTIVE",
    "WindowManagerPolicy.FLAG_PASS_TO_USER",
    "motion.isFromSource(InputDevice.SOURCE_MOUSE_RELATIVE)",
    "device.supportsSource(InputDevice.SOURCE_MOUSE)",
    "device.supportsSource(InputDevice.SOURCE_MOUSE_RELATIVE)",
    "device.isVirtual()",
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


class CapturedMouseDevicePatchTests(unittest.TestCase):
    def test_fr5_captured_events_come_from_the_guests_mouse(self):
        for android in versions():
            with self.subTest(android=android):
                text = patch(android, "0028")
                files = sorted({line[len("+++ b/"):] for line in text.splitlines() if line.startswith("+++ b/")})
                self.assertEqual([INPUT], files)
                body = "\n".join(added(text))
                for use in USES:
                    self.assertIn(use, body)
                # The captured mouse's flags join the wheel's and the keys' on the one call.
                self.assertIn("| dsaCapturedMousePolicyFlags(event, injectIntoUid));", body)
                # An injection into one uid's windows, and anything but a motion, keep Android's way.
                self.assertIn("if (injectIntoUid || !(event instanceof android.view.MotionEvent)) {", body)
                # On a display that is not interactive the event goes in as before.
                self.assertRegex(body, r"if \(!dsaDisplayInteractive\(displayId\)\) \{\s+return 0;")

    def test_fr5_the_patch_stacks_on_the_keyboards(self):
        # 0028 changes the lines 0026 added, so 0026 comes first in each release.
        for android in versions():
            with self.subTest(android=android):
                self.assertIn("dsaKeyPolicyFlags", "\n".join(added(patch(android, "0026"))))
                self.assertIn("                            | dsaKeyPolicyFlags(event, injectIntoUid));",
                              removed(patch(android, "0028")))

    def test_fr5_the_agent_names_the_daemons_mouse_as_the_captured_events_device(self):
        daemon = (REPO / MOUSE_SOURCE).read_text(encoding="utf-8")
        injector = (REPO / INJECTOR).read_text(encoding="utf-8")
        capture = (REPO / CAPTURE).read_text(encoding="utf-8")
        name = re.search(r'pub const NAME: &str = "([^"]+)";', daemon).group(1)
        self.assertEqual("DSA mouse", name)
        self.assertIn(f'const val GUEST_MOUSE = "{name}"', injector)
        self.assertIn("injector.mouseDevice()", capture)


if __name__ == "__main__":
    unittest.main()
