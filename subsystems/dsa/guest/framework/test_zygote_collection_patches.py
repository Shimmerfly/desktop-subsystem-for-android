"""Tests for the framework patch that has the zygote collect once before its first fork, not twice."""

import unittest

from test_services_beside_patches import ANDROIDS, changes, patch

ZYGOTE = "core/java/com/android/internal/os/ZygoteInit.java"


class ZygoteCollectionPatchTests(unittest.TestCase):
    def test_nfr4_the_primary_zygote_collects_once_and_still_runs_the_finalizers(self):
        both = [changes(patch(android, "0063")) for android in ANDROIDS]
        self.assertEqual(both[0], both[1])
        self.assertEqual(set(both[0]), {ZYGOTE})
        added, removed = both[0][ZYGOTE]
        self.assertEqual(added.count("System.gc();"), 1)
        self.assertLess(added.index("System.gc();"), added.index("System.runFinalization();"))
        self.assertEqual(removed.split(), ["gcAndFinalize();"])

    def test_nfr1_a_zygote_whose_first_fork_is_not_at_once_collects_as_before(self):
        added, _ = changes(patch("android17", "0063"))[ZYGOTE]
        words = " ".join(added.split())
        self.assertIn("if (startSystemServer) { finalizeBeforeFirstFork(); } else { gcAndFinalize(); }", words)


if __name__ == "__main__":
    unittest.main()
