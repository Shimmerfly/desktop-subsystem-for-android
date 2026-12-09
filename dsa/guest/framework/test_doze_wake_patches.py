"""Tests for the framework patch that tells the guest's agent when a wake in Doze ends (0029, in
services.jar).

While no app window is open, the host empties the VM's working set each time the guest settles.
An alarm or a push that wakes the guest in Doze reads memory back and says nothing when it ends,
so the power manager tells the agent: when it releases its wake lock suspend blocker (no wake lock
keeps the CPU up any more), the device is still in Doze, and the blocker was acquired while the
device was in Doze, it sends the agent's package a broadcast only a holder of DEVICE_POWER
receives. Whether the patch applies to the pinned source, after 0028, is checked by
.github/scripts/framework/check-patches.sh in the framework build; these tests check what it
changes, that it is told once per wake that began in Doze and at no other time, and that the
agent listens for exactly what it sends."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
BASE = HERE / "patches/frameworks/base"
VERSIONS = ("android16", "android17")
SERVICE = "services/core/java/com/android/server/power/PowerManagerService.java"
AGENT_POWER = (REPO / "dsa/guest/agent/src/main/kotlin/io/github/thisisthepy/dsa/agent/platform/"
               "AndroidDevicePower.kt")
ACTION = "io.github.thisisthepy.dsa.agent.action.DOZE_WAKE_ENDED"


def patch(android):
    found = list((BASE / android).glob("0029-*.patch"))
    assert len(found) == 1, android
    return found[0].read_text(encoding="utf-8").replace("\r\n", "\n")


def diff_lines(text, marker):
    """The lines of the diff that start with `marker` ("+" added, "-" removed), without it. The
    commit message above the diff has lines of its own, so only what follows "+++ b/" counts."""
    found = []
    in_diff = False
    for line in text.splitlines():
        if line.startswith("+++ b/"):
            in_diff = True
            continue
        if line.startswith("--- a/"):
            continue
        if in_diff and line.startswith(marker):
            found.append(line[1:])
    return found


def added(text):
    return "\n".join(diff_lines(text, "+"))


def hunk_after(text, anchor):
    """The added lines that directly follow the context line `anchor` in the diff."""
    lines = text.splitlines()
    for i, line in enumerate(lines):
        if line.startswith(" ") and line[1:].strip() == anchor:
            body = []
            for following in lines[i + 1:]:
                if not following.startswith("+"):
                    break
                body.append(following[1:].strip())
            if body:
                return body
    raise AssertionError(f"no added lines after {anchor!r}")


class DozeWakePatchTests(unittest.TestCase):
    def test_nfr1_the_patch_changes_only_the_power_manager(self):
        for android in VERSIONS:
            headers = [l for l in patch(android).splitlines() if l.startswith(("--- a/", "+++ b/"))]
            self.assertEqual(headers, [f"--- a/{SERVICE}", f"+++ b/{SERVICE}"], android)

    def test_nfr1_every_line_of_the_power_manager_stays_as_in_aosp(self):
        # Nothing is removed: the blockers are acquired and released as before.
        for android in VERSIONS:
            self.assertEqual(diff_lines(patch(android), "-"), [], android)

    def test_nfr1_both_releases_get_the_same_change(self):
        self.assertEqual(added(patch("android16")), added(patch("android17")))

    def test_nfr1_a_wake_counts_from_doze_only_when_its_blocker_was_taken_in_doze(self):
        for android in VERSIONS:
            text = patch(android)
            self.assertEqual(
                hunk_after(text, "mHoldingWakeLockSuspendBlocker = true;"),
                ["mDsaWakeBeganInDoze = mDeviceIdleMode;"], android)

    def test_nfr1_the_agent_is_told_once_when_a_wake_that_began_in_doze_ends_there(self):
        for android in VERSIONS:
            text = patch(android)
            self.assertEqual(
                hunk_after(text, "mHoldingWakeLockSuspendBlocker = false;"),
                ["if (mDsaWakeBeganInDoze && mDeviceIdleMode) {",
                 "dsaTellAgentDozeWakeEnded();",
                 "}"], android)
            # Told from nowhere else: the release of the blocker is the only caller.
            self.assertEqual(added(text).count("dsaTellAgentDozeWakeEnded()"), 2, android)

    def test_nfr1_only_the_agent_hears_it_and_nothing_waits_on_it(self):
        for android in VERSIONS:
            text = added(patch(android))
            self.assertIn(f'"{ACTION}"', text, android)
            self.assertIn('DSA_AGENT_PACKAGE = "io.github.thisisthepy.dsa.agent"', text, android)
            self.assertIn(".setPackage(DSA_AGENT_PACKAGE)", text, android)
            self.assertIn("Intent.FLAG_RECEIVER_REGISTERED_ONLY", text, android)
            self.assertIn("android.Manifest.permission.DEVICE_POWER", text, android)
            # Sent later on the service's handler with its own identity, so the caller that let
            # go of the last wake lock waits on nothing, and no wake lock is taken for it.
            self.assertIn("mHandler.post(", text, android)
            self.assertIn("Binder.clearCallingIdentity()", text, android)
            self.assertIn("Binder.restoreCallingIdentity(ident)", text, android)
            self.assertNotIn("acquire(", text, android)
            self.assertNotIn("newWakeLock", text, android)

    def test_nfr1_the_agent_listens_for_what_the_power_manager_sends(self):
        source = AGENT_POWER.read_text(encoding="utf-8")
        self.assertIn(f'ACTION_DOZE_WAKE_ENDED = "{ACTION}"', source)
        self.assertIn('DEVICE_POWER = "android.permission.DEVICE_POWER"', source)
        receiver = re.search(r"override fun listenDozeWakeEnded\(.*?\n    \}\n", source, re.S)
        self.assertIsNotNone(receiver)
        body = receiver.group(0)
        self.assertIn("IntentFilter(ACTION_DOZE_WAKE_ENDED)", body)
        self.assertIn("DEVICE_POWER,", body)
        self.assertIn("Context.RECEIVER_NOT_EXPORTED", body)


if __name__ == "__main__":
    unittest.main()
