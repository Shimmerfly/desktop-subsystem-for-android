"""Tests for the framework patches that say when the guest's agent, which is home, gets its process."""

import unittest
from pathlib import Path

from test_services_beside_patches import ANDROIDS, SERVER, changes, patch

HERE = Path(__file__).resolve().parent
ACTIVITIES = "services/core/java/com/android/server/am/ActivityManagerService.java"
AGENT = '"io.github.thisisthepy.dsa.agent"'


class AgentStartPatchTests(unittest.TestCase):
    def test_nfr4_the_agent_starts_right_before_the_phase_in_which_apps_may(self):
        for android in ANDROIDS:
            with self.subTest(android=android):
                text = patch(android, "0057")
                files = changes(text)
                self.assertEqual(set(files), {ACTIVITIES, SERVER})
                added, removed = files[SERVER]
                self.assertEqual(removed, "")
                self.assertEqual(added.count("mActivityManagerService.startDsaAgent();"), 1)
                # After the wait for the WebView, and before the phase: both are lines of Android's own.
                server = text[text.index(f"+++ b/{SERVER}"):]
                before = server.index("                 ConcurrentUtils.waitForFutureNoInterrupt(webviewPrep")
                start = server.index("+                mActivityManagerService.startDsaAgent();")
                phase = server.index("             mSystemServiceManager.startBootPhase(t, "
                                     "SystemService.PHASE_THIRD_PARTY_APPS_CAN_START);")
                self.assertLess(before, start)
                self.assertLess(start, phase)
                # A step that begins also ends, or every later step of the record is one too deep.
                self.assertEqual(added.count("t.traceBegin("), added.count("t.traceEnd()"))

    def test_nfr4_only_the_agent_starts_earlier_and_every_persistent_app_still_starts(self):
        for android in ANDROIDS:
            with self.subTest(android=android):
                added, removed = changes(patch(android, "0057"))[ACTIVITIES]
                self.assertEqual(removed, "")
                self.assertIn(f"DSA_AGENT_PACKAGE = {AGENT};", added)
                self.assertIn("startPersistentApps(PackageManager.MATCH_DIRECT_BOOT_AWARE, DSA_AGENT_PACKAGE);",
                              added)
                self.assertIn("if (only != null && !only.equals(app.packageName)) continue;", added)
                self.assertIn("startPersistentApps(matchFlags, null /* every one */);", added)

    def test_nfr4_the_agent_waits_with_the_other_apps_until_processes_may_start(self):
        for android in ANDROIDS:
            with self.subTest(android=android):
                files = changes(patch(android, "0058"))
                self.assertEqual(set(files), {ACTIVITIES})
                added, removed = files[ACTIVITIES]
                self.assertEqual(removed.strip(), "return (ai.flags&ApplicationInfo.FLAG_PERSISTENT) != 0;")
                code = " ".join(line.strip() for line in added.splitlines() if not line.strip().startswith("//"))
                self.assertEqual(code, "return (ai.flags&ApplicationInfo.FLAG_PERSISTENT) != 0 "
                                       "&& !DSA_AGENT_PACKAGE.equals(ai.packageName);")

    def test_nfr4_both_versions_make_the_same_change(self):
        for number in ("0057", "0058"):
            both = [changes(patch(android, number)) for android in ANDROIDS]
            self.assertEqual(both[0], both[1], number)

    def test_nfr4_the_agent_of_the_patches_is_the_home_the_image_has(self):
        manifest = (HERE.parent / "agent/src/main/AndroidManifest.xml").read_text(encoding="utf-8")
        self.assertIn('android:persistent="true"', manifest)
        self.assertIn('android:name="android.intent.category.HOME"', manifest)
        # Started before the user's storage opens, so it has to run without it.
        self.assertIn('android:directBootAware="true"', manifest)
        self.assertIn(f'package={AGENT}', manifest)

    def test_nfr4_a_failed_start_of_the_agent_fails_the_boot_test(self):
        lines = (HERE.parents[3] / ".github/scripts/kernel-boot/kernel-lines.tsv").read_text(encoding="utf-8")
        self.assertIn("forbidden\tFailure starting process io.github.thisisthepy.dsa.agent\t", lines)


if __name__ == "__main__":
    unittest.main()
