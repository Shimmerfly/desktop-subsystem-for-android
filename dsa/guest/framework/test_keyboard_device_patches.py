"""Tests for framework patch 0026 (services.jar), which keeps the guest's keyboard as the device
of the keys the agent injects.

The input dispatcher counts every injected event as the virtual keyboard's (device -1) unless it
comes filtered, so KeyEvent.getDevice() of a host key was a virtual keyboard, which some games
refuse. The control daemon makes "DSA keyboard", a physical alphabetic keyboard on uinput, the
agent names it as every key's device, and the patch injects such a key filtered, applying the
policy a filtered key skips as the native side does. Whether the patch applies to the pinned
source is checked by .github/scripts/framework/check-patches.sh in the framework build; these
tests check what it changes, for every Android release DSA ships, and the names it uses, read at
the frameworks/base commits the images are built from."""

import json
import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
BASE = HERE / "patches/frameworks/base"
INPUT = "services/core/java/com/android/server/input/InputManagerService.java"
KEYBOARD_SOURCE = "dsa/guest/channeld/src/guest_keyboard.rs"
INJECTOR = "dsa/guest/agent/src/main/kotlin/io/github/thisisthepy/dsa/agent/platform/AndroidInputInjector.kt"

# What the patch calls, each read in the pinned sources of both releases (16: 45034f06,
# 17: 94b4c163): InputManagerService.interceptKeyBeforeQueueing(KeyEvent, int) and
# getInputDevice(int); WindowManagerPolicyConstants' FLAG_INJECTED 0x01000000, FLAG_TRUSTED
# 0x02000000 and FLAG_FILTERED 0x04000000; WindowManagerPolicy.ACTION_PASS_TO_USER, statically
# imported by InputManagerService; InputDevice.KEYBOARD_TYPE_ALPHABETIC and isVirtual().
USES = [
    "interceptKeyBeforeQueueing(key,",
    "getInputDevice(key.getDeviceId())",
    "WindowManagerPolicy.FLAG_INJECTED",
    "WindowManagerPolicy.FLAG_TRUSTED",
    "WindowManagerPolicy.FLAG_FILTERED",
    "ACTION_PASS_TO_USER",
    "InputDevice.KEYBOARD_TYPE_ALPHABETIC",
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


class KeyboardDevicePatchTests(unittest.TestCase):
    def test_fr5_keys_come_from_a_physical_keyboard_device(self):
        for android in versions():
            with self.subTest(android=android):
                text = patch(android, "0026")
                files = sorted({line[len("+++ b/"):] for line in text.splitlines() if line.startswith("+++ b/")})
                self.assertEqual([INPUT], files)
                body = "\n".join(added(text))
                for use in USES:
                    self.assertIn(use, body)
                # The key's flags join the wheel's on the one injection call.
                self.assertIn("| dsaKeyPolicyFlags(event, injectIntoUid));", body)
                # An injection into one uid's windows, and anything but a key, keep Android's way.
                self.assertIn("if (injectIntoUid || !(event instanceof KeyEvent)) {", body)
                # The user gets the key only when the window manager's policy passes it.
                self.assertRegex(body, r"if \(\(actions & ACTION_PASS_TO_USER\) != 0\) \{\s+flags \|= WindowManagerPolicy.FLAG_PASS_TO_USER;")

    def test_fr5_the_patch_stacks_on_the_wheels(self):
        # 0026 changes the lines 0024 added, so 0024 comes first in each release.
        for android in versions():
            with self.subTest(android=android):
                self.assertIn("dsaWheelPolicyFlags", "\n".join(added(patch(android, "0024"))))
                removed = [line[1:] for line in patch(android, "0026").splitlines()
                           if line.startswith("-") and not line.startswith("---")]
                self.assertIn("                            | dsaWheelPolicyFlags(event, injectIntoUid));", removed)

    def test_fr5_the_agent_finds_the_keyboard_the_daemon_makes(self):
        daemon = (REPO / KEYBOARD_SOURCE).read_text(encoding="utf-8")
        agent = (REPO / INJECTOR).read_text(encoding="utf-8")
        name = re.search(r'pub const NAME: &str = "([^"]+)";', daemon).group(1)
        self.assertEqual("DSA keyboard", name)
        self.assertIn(f'const val GUEST_KEYBOARD = "{name}"', agent)
        self.assertIn("InputDevice.KEYBOARD_TYPE_ALPHABETIC", agent)


if __name__ == "__main__":
    unittest.main()
