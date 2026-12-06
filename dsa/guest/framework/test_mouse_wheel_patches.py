"""Tests for the framework patches of the mouse wheel: 0023 (framework.jar), which gives a
framework list's edge the stretch under a mouse's wheel that it has under a finger, and 0024
(services.jar), which keeps the guest's mouse as the device of the wheel the agent injects.

ScrollView, HorizontalScrollView and AbsListView (ListView, GridView) stretched their edge for a
rotary encoder's step past the end and left a mouse's wheel out (`!event.isFromSource(
InputDevice.SOURCE_MOUSE)`). The input manager injected every event as the virtual keyboard's,
so MotionEvent.getDevice() of the wheel was no mouse. Whether the patches apply to the pinned
source is checked by .github/scripts/framework/check-patches.sh in the framework build; these
tests check what they change, for every Android release DSA ships."""

import json
import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
BASE = HERE / "patches/frameworks/base"
COMMITS = {"android16": "45034f0663f960d9ee5fb0a101a4732b71f6e2f4",
           "android17": "94b4c163b7dfe5ce3607f7bb8456f9573f7de57d"}
WIDGETS = "core/java/android/widget"
INPUT = "services/core/java/com/android/server/input/InputManagerService.java"
MOUSE_SOURCE = "dsa/guest/channeld/src/guest_mouse.rs"
INJECTOR = "dsa/guest/agent/src/main/kotlin/io/github/thisisthepy/dsa/agent/platform/AndroidInputInjector.kt"
# WindowManagerPolicyConstants' values, the same in Android 16 and 17.
FLAG_FILTERED = 0x04000000
FLAG_INTERACTIVE = 0x20000000
FLAG_PASS_TO_USER = 0x40000000


def versions():
    """Every Android release DSA ships an image of, as dsa/android-versions.json lists them."""
    majors = json.loads((REPO / "dsa/android-versions.json").read_text(encoding="utf-8"))["supported_majors"]
    return [f"android{major}" for major in majors]


def patch(android, number):
    found = list((BASE / android).glob(f"{number}-*.patch"))
    assert len(found) == 1, (android, number)
    return found[0].read_text(encoding="utf-8").replace("\r\n", "\n")


def lines(text, marker, path=None):
    """The lines of `path` (or every file) that start with `marker` ("+" added, "-" removed)."""
    found = []
    current = None
    for line in text.splitlines():
        if line.startswith("+++ b/"):
            current = line[len("+++ b/"):]
        elif line.startswith("--- a/"):
            continue
        elif line.startswith(marker) and path in (None, current):
            found.append(line[1:])
    return found


def paths(text):
    return sorted({line[len("+++ b/"):] for line in text.splitlines() if line.startswith("+++ b/")})


def method(joined, signature):
    """The body of the method that starts with `signature` among the added lines."""
    start = joined.index(signature)
    depth = 0
    for i in range(start, len(joined)):
        if joined[i] == "{":
            depth += 1
        elif joined[i] == "}":
            depth -= 1
            if depth == 0:
                return joined[start:i + 1]
    raise AssertionError(f"{signature} does not end")


def wheel_policy(scroll, from_mouse, device_is_mouse_with_wheel, display, non_interactive,
                 into_uid=False):
    """dsaWheelPolicyFlags, as the patch writes it (checked against its text below)."""
    if into_uid or not scroll or not from_mouse or not device_is_mouse_with_wheel:
        return 0
    if display in non_interactive:
        return 0
    return FLAG_FILTERED | FLAG_INTERACTIVE | FLAG_PASS_TO_USER


class MouseWheelPatchTests(unittest.TestCase):
    def test_fr5_every_supported_android_has_both_patches_for_its_own_source(self):
        for android in versions():
            with self.subTest(android=android):
                self.assertIn(android, COMMITS)
                for number in ("0023", "0024"):
                    text = patch(android, number)
                    self.assertIn(f"Applies to frameworks/base at\n{COMMITS[android]}", text)

    def test_fr5_a_framework_lists_edge_stretches_under_a_mouses_wheel(self):
        for android in versions():
            with self.subTest(android=android):
                text = patch(android, "0023")
                # framework.jar only: the widgets, nothing else.
                self.assertEqual(paths(text), [f"{WIDGETS}/AbsListView.java",
                                               f"{WIDGETS}/HorizontalScrollView.java",
                                               f"{WIDGETS}/ScrollView.java"])
                removed = lines(text, "-")
                added = lines(text, "+")
                # Each widget loses the mouse's exclusion and nothing else.
                for widget in ("ScrollView", "HorizontalScrollView"):
                    path = f"{WIDGETS}/{widget}.java"
                    self.assertEqual(len([l for l in lines(text, "-", path)
                                          if "!event.isFromSource(InputDevice.SOURCE_MOUSE)" in l]), 1, path)
                    self.assertTrue(any(l.strip() == "boolean canOverscroll = (overscrollMode == OVER_SCROLL_ALWAYS"
                                        for l in lines(text, "+", path)), path)
                abs_list = f"{WIDGETS}/AbsListView.java"
                self.assertEqual(
                    [l.strip() for l in lines(text, "-", abs_list)],
                    ["} else if (!event.isFromSource(InputDevice.SOURCE_MOUSE) && motionView != null"])
                self.assertIn("} else if (motionView != null", [l.strip() for l in lines(text, "+", abs_list)])
                # The pull and its release, which make the stretch spring back, are untouched.
                for line in removed + added:
                    self.assertNotIn("onPullDistance", line)
                    self.assertNotIn("onRelease", line)
                    self.assertNotIn("getScrollRange", line)
                self.assertFalse(any("SOURCE_MOUSE" in l for l in added))
                # The overscroll mode still rules: NEVER shows nothing, IF_CONTENT_SCROLLS only
                # for content that scrolls.
                context = [l for l in text.splitlines() if l.startswith(" ")]
                self.assertTrue(any("OVER_SCROLL_IF_CONTENT_SCROLLS && range > 0" in l for l in context))
                self.assertTrue(any("!contentFits()" in l for l in context))

    def test_fr5_the_wheel_keeps_the_guests_mouse_as_its_device(self):
        for android in versions():
            with self.subTest(android=android):
                text = patch(android, "0024")
                self.assertEqual(paths(text), [INPUT])
                joined = "\n".join(lines(text, "+"))
                # The injection adds the wheel's flags to Android's own.
                self.assertIn("-                    WindowManagerPolicy.FLAG_DISABLE_KEY_REPEAT);", text)
                self.assertIn("WindowManagerPolicy.FLAG_DISABLE_KEY_REPEAT\n"
                              "                            | dsaWheelPolicyFlags(event, injectIntoUid));", joined)
                body = method(joined, "private int dsaWheelPolicyFlags(InputEvent event, boolean injectIntoUid) {")
                # Only an untargeted scroll from SOURCE_MOUSE naming a mouse with a wheel.
                self.assertIn("if (injectIntoUid || !(event instanceof android.view.MotionEvent)) {", body)
                self.assertIn("motion.getActionMasked() != android.view.MotionEvent.ACTION_SCROLL", body)
                self.assertIn("!motion.isFromSource(InputDevice.SOURCE_MOUSE)", body)
                self.assertIn("getInputDevice(motion.getDeviceId())", body)
                self.assertIn("!device.supportsSource(InputDevice.SOURCE_MOUSE)", body)
                self.assertIn("device.getMotionRange(android.view.MotionEvent.AXIS_VSCROLL,", body)
                # The native policy a filtered event skips, applied as it applies it to an
                # injected one: passed to the user only while its display is interactive.
                self.assertIn("for (int nonInteractive : mDsaNonInteractiveDisplays) {", body)
                self.assertIn("? Display.DEFAULT_DISPLAY : motion.getDisplayId();", body)
                self.assertIn("return WindowManagerPolicy.FLAG_FILTERED | WindowManagerPolicy.FLAG_INTERACTIVE\n"
                              "                | WindowManagerPolicy.FLAG_PASS_TO_USER;", body)
                self.assertEqual(body.count("return 0;"), 4)
                # Kept from the power manager's own event, the array the native side gets.
                self.assertIn("mDsaNonInteractiveDisplays = nonInteractive;", joined)
                self.assertIn("mNative.setNonInteractiveDisplays(nonInteractive);", joined)
                self.assertIn("private volatile int[] mDsaNonInteractiveDisplays = new int[0];", joined)
                # Nothing that waits or asks again: no timer, handler or thread.
                for word in ("Handler", "postDelayed", "Thread", "sleep", "Timer"):
                    self.assertNotIn(word, joined)

    def test_fr5_the_wheel_policy_passes_only_the_guests_wheel_on_an_interactive_display(self):
        flags = FLAG_FILTERED | FLAG_INTERACTIVE | FLAG_PASS_TO_USER
        self.assertEqual(wheel_policy(True, True, True, 0, []), flags)
        self.assertEqual(wheel_policy(True, True, True, 0, [2]), flags)
        # A display that is not interactive: unfiltered, as before, and dropped as before.
        self.assertEqual(wheel_policy(True, True, True, 0, [0]), 0)
        # Anything else keeps the virtual keyboard's device.
        self.assertEqual(wheel_policy(False, True, True, 0, []), 0)
        self.assertEqual(wheel_policy(True, False, True, 0, []), 0)
        self.assertEqual(wheel_policy(True, True, False, 0, []), 0)
        self.assertEqual(wheel_policy(True, True, True, 0, [], into_uid=True), 0)

    def test_fr5_the_agent_finds_the_mouse_the_daemon_makes(self):
        daemon = (REPO / MOUSE_SOURCE).read_text(encoding="utf-8")
        agent = (REPO / INJECTOR).read_text(encoding="utf-8")
        name = re.search(r'pub const NAME: &str = "([^"]+)";', daemon).group(1)
        self.assertIn(f'const val GUEST_MOUSE = "{name}"', agent)
        # Both wheels, so the framework gives the device AXIS_VSCROLL and AXIS_HSCROLL.
        for axis in ("REL_WHEEL", "REL_HWHEEL", "REL_WHEEL_HI_RES", "REL_HWHEEL_HI_RES"):
            self.assertIn(f"(EV_REL, {axis}),", daemon)
        # The agent learns of the device from the framework's events, not by asking per event.
        self.assertIn("registerInputDeviceListener(this, Handler(Looper.getMainLooper()))", agent)
        self.assertIn("override fun wheelDevice(): Int? = guestMouse", agent)


if __name__ == "__main__":
    unittest.main()
