"""Tests for framework patch 0025 (framework.jar), which lets a mouse click land under a scroll
bar thumb that is not drawn.

ViewGroup.onInterceptTouchEvent takes a mouse's primary press from the children when
View.isOnScrollbarThumb says it is on the thumb, and that test looked at the thumb's touch area
(at least 48 dp wide at the view's edge) whether or not the scroll bar was drawn. A faded scroll
bar starts no drag (View.handleScrollBarDragging), so the press went nowhere and the click under
it was lost. Whether the patch applies to the pinned source is checked by
.github/scripts/framework/check-patches.sh in the framework build; these tests check what it
changes, for every Android release DSA ships."""

import json
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
BASE = HERE / "patches/frameworks/base"
VIEW = "core/java/android/view/View.java"


def versions():
    """Every Android release DSA ships an image of, as dsa/android-versions.json lists them."""
    majors = json.loads((REPO / "dsa/android-versions.json").read_text(encoding="utf-8"))["supported_majors"]
    return [f"android{major}" for major in majors]


def patch(android):
    found = list((BASE / android).glob("0025-*.patch"))
    assert len(found) == 1, android
    return found[0].read_text(encoding="utf-8").replace("\r\n", "\n")


def changed(text, marker):
    """The lines that start with `marker` ("+" added, "-" removed), without file headers."""
    return [line[1:] for line in text.splitlines()
            if line.startswith(marker) and not line.startswith(("+++", "---"))]


class ScrollbarThumbPatchTests(unittest.TestCase):
    def test_fr5_every_supported_android_has_the_patch_for_view_alone(self):
        for android in versions():
            with self.subTest(android=android):
                text = patch(android)
                files = sorted({line[len("+++ b/"):] for line in text.splitlines() if line.startswith("+++ b/")})
                self.assertEqual([VIEW], files)
                # It only adds: nothing of Android's is taken away.
                self.assertEqual([], changed(text, "-"))

    def test_fr5_a_mouse_press_finds_no_thumb_while_the_scroll_bar_is_off(self):
        for android in versions():
            with self.subTest(android=android):
                text = patch(android)
                added = "\n".join(changed(text, "+"))
                self.assertIn("mScrollCache.state == ScrollabilityCache.OFF", added)
                self.assertIn("return false;", added)
                # The check sits in isOnScrollbarThumb, ahead of both thumbs' tests, which the
                # parent's interception and the pointer icon both call.
                context = [line[1:] for line in text.splitlines() if line.startswith(" ")]
                self.assertIn("    boolean isOnScrollbarThumb(float x, float y) {", context)
                self.assertIn(
                    "        return isOnVerticalScrollbarThumb(x, y) || isOnHorizontalScrollbarThumb(x, y);",
                    context,
                )

    def test_fr5_the_patch_says_what_it_changes(self):
        for android in versions():
            with self.subTest(android=android):
                text = patch(android)
                self.assertTrue(text.startswith("Subject: "))


if __name__ == "__main__":
    unittest.main()
