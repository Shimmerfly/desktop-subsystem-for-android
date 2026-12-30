"""Tests for the framework patch that starts Settings for the battery's level only when it is charged."""

import unittest

from test_services_beside_patches import ANDROIDS, changes, patch

BATTERY = "services/core/java/com/android/server/BatteryService.java"


class BatteryLevelPatchTests(unittest.TestCase):
    def setUp(self):
        both = [changes(patch(android, "0071")) for android in ANDROIDS]
        self.assertEqual(both[0], both[1])
        self.assertEqual(set(both[0]), {BATTERY})
        self.added, self.removed = both[0][BATTERY]

    def test_nfr1_only_settings_is_left_out_and_only_while_the_battery_is_not_charged(self):
        self.assertIn('charged ? null : new String[] {"com.android.settings"},', self.added)
        # What Settings takes for charged, and a broadcast without a level goes to everybody.
        for charged in ("last == null", "== BatteryManager.BATTERY_STATUS_FULL",
                        "last.getInt(BatteryManager.EXTRA_LEVEL) >= BATTERY_SCALE;"):
            self.assertIn(charged, self.added)

    def test_nfr1_everybody_else_gets_the_broadcast_as_before(self):
        self.assertIn("mContext.sendBroadcastAsUser(intent, UserHandle.ALL,", self.removed)
        self.assertIn("new String[] {android.Manifest.permission.BATTERY_STATS}, null,", self.added)
        self.assertIn("AppOpsManager.OP_NONE, null, false, false, UserHandle.USER_ALL);", self.added)


if __name__ == "__main__":
    unittest.main()
