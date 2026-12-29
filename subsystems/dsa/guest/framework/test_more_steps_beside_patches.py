"""Tests for the framework patch that runs two more steps of the start beside the main thread."""

import re
import unittest

from test_services_beside_patches import ANDROIDS, MANAGER, SERVER, changes, patch


class MoreStepsBesidePatchTests(unittest.TestCase):
    def test_nfr4_both_versions_make_the_same_change(self):
        both = [changes(patch(android, "0070")) for android in ANDROIDS]
        self.assertEqual(both[0], both[1])
        self.assertEqual(set(both[0]), {SERVER, MANAGER})
        self.assertEqual(both[0][MANAGER][1], "")

    def test_nfr4_the_audit_logs_job_is_scheduled_on_the_starts_own_pool(self):
        added, removed = changes(patch("android17", "0070"))[SERVER]
        # The same call and the same report of a failure, on another thread.
        for line in removed.splitlines():
            self.assertIn(line.strip(), [one.strip() for one in added.splitlines()])
        self.assertIn('SystemServerInitThreadPool.submit(() -> {', added)
        self.assertNotIn("new Thread", added)

    def test_nfr4_no_service_runs_beside_two_phases(self):
        for android in ANDROIDS:
            names = [name for number in ("0054", "0056", "0070")
                     for name in re.findall(r'"(com\.android\.server\.[\w.$]+)",', changes(patch(android, number))[MANAGER][0])]
            self.assertIn("com.android.server.stats.StatsCompanion$Lifecycle", names)
            # Map.of refuses a name twice, and takes ten at most.
            self.assertEqual(len(names), len(set(names)))
            self.assertLessEqual(len(names), 10)


if __name__ == "__main__":
    unittest.main()
