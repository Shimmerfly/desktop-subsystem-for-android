"""Tests for the framework patch that collects the system server's garbage before the host takes the
memory of a resting device (0074, in services.jar).

A collection touches every object of the heap. One that comes right after the host took the memory
brings all of it back, so it has to come before the agent tells the host that a wake in Doze has
ended. Whether the patch applies to the pinned source is checked by
.github/scripts/framework/check-patches.sh in the framework build."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
BASE = HERE / "patches/frameworks/base"
VERSIONS = ("android16", "android17")
SERVER = "services/core/java/com/android/server"


def patch(android):
    found = list((BASE / android).glob("0074-*.patch"))
    assert len(found) == 1, android
    text = found[0].read_text(encoding="utf-8").replace("\r\n", "\n")
    return text[text.index("\ndiff --git ") + 1:]


def lines(text, *marks):
    return [line[1:].strip() for line in text.splitlines()
            if line.startswith(marks) and not line.startswith(("+++", "---"))]


class CollectBeforeRestPatchTests(unittest.TestCase):
    def test_nfr1_it_changes_only_the_power_manager_and_our_own_class(self):
        for android in VERSIONS:
            self.assertEqual(re.findall(r"^\+\+\+ b/(.*)$", patch(android), re.M),
                             [f"{SERVER}/DsaOnCallServices.java",
                              f"{SERVER}/power/PowerManagerService.java"], android)

    def test_nfr1_both_releases_get_the_same_change(self):
        self.assertEqual(lines(patch("android16"), "+", "-"), lines(patch("android17"), "+", "-"))

    def test_nfr1_the_agent_is_told_only_after_the_collection(self):
        for android in VERSIONS:
            new = lines(patch(android), "+", " ")
            told = new.index("DsaOnCallServices.onceCollected(() -> {")
            self.assertIn("mContext.sendBroadcastAsUser(intent, UserHandle.ALL,", new[told:], android)
            self.assertIn("mHandler.post(() -> {", lines(patch(android), "-"), android)
            body = new[new.index("public static void onceCollected(Runnable then) {"):]
            self.assertLess(body.index("Runtime.getRuntime().gc();"), body.index("then.run();"), android)

    def test_nfr1_what_the_resting_services_free_is_collected_with_it(self):
        for android in VERSIONS:
            new = lines(patch(android), "+", " ")
            self.assertEqual(new[new.index("DsaOnCallServices.deviceRests();") + 1],
                             "dsaTellAgentDozeWakeEnded();", android)

    def test_nfr1_a_wake_that_left_little_behind_has_no_collection(self):
        for android in VERSIONS:
            new = lines(patch(android), "+")
            check = new.index("if (usedBytes() - sHeldBytes >= WORTH_COLLECTING_BYTES) {")
            self.assertEqual(new[check + 1:check + 4],
                             ["Runtime.getRuntime().gc();", "sHeldBytes = usedBytes();", "}"], android)

    def test_nfr1_whoever_ends_the_wake_waits_for_nothing_and_no_timer_runs(self):
        for android in VERSIONS:
            new = "\n".join(lines(patch(android), "+"))
            self.assertIn("BackgroundThread.getHandler().post(() -> {", new, android)
            for word in ("postDelayed", "sleep(", "newWakeLock", "acquire("):
                self.assertNotIn(word, new, android)


if __name__ == "__main__":
    unittest.main()
