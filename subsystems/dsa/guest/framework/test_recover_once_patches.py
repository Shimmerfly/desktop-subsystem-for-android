"""Tests that an app which opens as the graphics renderer starts again makes its GPU context once.

The renderer ends while nothing is drawn and starts again with the next app. SurfaceFlinger then
finds its own device lost, makes a new one, and tells every process that the GPU was reset, for
those whose windows would stay as they were. The app that opened had just made its first context,
on the new renderer. It dropped it, made a throwaway one to see whether the GPU answers, and then a
third: on the owner's PC that took another 0.46 s before the app's first frame, and the renderer
made three devices for it. Only a context that is older than SurfaceFlinger's recovery is made again.

Whether the patch applies to the pinned source is checked by
.github/scripts/framework/check-patches.sh in the framework build; these tests check what it says."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
BASE = HERE / "patches/frameworks/base"


def added(android):
    text = (BASE / android / "0001-recover-hwui-from-a-gpu-device-loss.patch").read_text(encoding="utf-8")
    return "\n".join(line[1:] for line in text.replace("\r\n", "\n").splitlines()
                     if line.startswith("+") and not line.startswith("+++"))


def function(joined, signature):
    start = joined.index(signature)
    return joined[start:joined.index("\n}\n", start)]


class RecoverOncePatchTests(unittest.TestCase):
    def test_nfr4_a_context_made_as_surfaceflinger_recovered_is_kept(self):
        for android in ("android16", "android17"):
            elsewhere = function(added(android), "void RenderThread::onGpuResetElsewhere()")
            guard = re.search(r"if \((.*?)\) \{\n\s*// This process made its context", elsewhere, re.S)
            self.assertIsNotNone(guard, android)
            self.assertIn("mContextMade < kRecentReset", guard.group(1), android)
            # Also one that never lost a context: that is the app which just opened.
            self.assertNotIn("resetCount", guard.group(1), android)
            self.assertLess(guard.start(), elsewhere.index("handleDeviceLoss();"), android)

    def test_nfr5_an_older_context_is_still_made_again(self):
        for android in ("android16", "android17"):
            joined = added(android)
            self.assertIn("kRecentReset{3}", joined, android)
            self.assertIn("handleDeviceLoss();", function(joined, "void RenderThread::onGpuResetElsewhere()"))

    def test_nfr4_both_kinds_of_context_say_when_they_were_made(self):
        for android in ("android16", "android17"):
            made = "mContextMade = gpurecovery::DeviceLossRecovery::Clock::now();"
            self.assertEqual(added(android).count(made), 2, android)


if __name__ == "__main__":
    unittest.main()
