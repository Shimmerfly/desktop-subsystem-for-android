"""Tests for the framework patch that does not animate a colour change that changes nothing."""

import unittest

from test_services_beside_patches import ANDROIDS, changes, patch

COLOURS = "services/core/java/com/android/server/display/color/ColorDisplayService.java"


class StillColoursPatchTests(unittest.TestCase):
    def test_nfr10_only_a_change_to_the_same_matrix_is_not_animated(self):
        both = [changes(patch(android, "0069")) for android in ANDROIDS]
        self.assertEqual(both[0], both[1])
        self.assertEqual(set(both[0]), {COLOURS})
        added, removed = both[0][COLOURS]
        self.assertEqual(removed.strip(), "if (immediate) {")
        # No matrix set yet is the one that changes nothing, as the animation takes it.
        self.assertIn("if (immediate || java.util.Arrays.equals(from == null ? MATRIX_IDENTITY : from, to)) {", added)


if __name__ == "__main__":
    unittest.main()
