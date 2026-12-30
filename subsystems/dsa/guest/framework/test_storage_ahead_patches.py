"""Tests for the framework patch that prepares the apps' storage while the start of Android ends."""

import unittest

from test_services_beside_patches import ANDROIDS, changes, patch

ACTIVITIES = "services/core/java/com/android/server/am/ActivityManagerService.java"
USERS = "services/core/java/com/android/server/am/UserController.java"


class StorageAheadPatchTests(unittest.TestCase):
    def test_nfr4_both_versions_make_the_same_change(self):
        # Android 17 asks the same question of the storage through its injector.
        both = [changes(patch(android, "0067").replace(
            "StorageManager.isCeStorageUnlocked", "mInjector.isCeStorageUnlocked")) for android in ANDROIDS]
        self.assertEqual(both[0], both[1])
        self.assertEqual(set(both[0]), {ACTIVITIES, USERS})

    def test_nfr4_the_storage_is_prepared_once_on_one_thread(self):
        for android in ANDROIDS:
            users = patch(android, "0067")
            users = users[users.index(f"+++ b/{USERS}"):]
            ahead = users[users.index("void prepareStorageAhead("):]
            for one, next_one in (("FgThread.getHandler().post(", "mStoragePreparedAhead.contains(userId)) return;"),
                                  ("mStoragePreparedAhead.contains(userId)) return;", "isCeStorageUnlocked(userId)"),
                                  ("isCeStorageUnlocked(userId)", "onBeforeUnlockUser(userId);"),
                                  ("onBeforeUnlockUser(userId);", "mStoragePreparedAhead.add(userId);")):
                self.assertLess(ahead.index(one), ahead.index(next_one), android)
            opening = users[:users.index("void prepareStorageAhead(")]
            self.assertLess(opening.index("+            if (!mStoragePreparedAhead.remove(userId)) {"),
                            opening.index("+                mInjector.getUserManager().onBeforeUnlockUser(userId);"))

    def test_nfr4_the_user_stays_locked_until_android_has_booted(self):
        for android in ANDROIDS:
            added = changes(patch(android, "0067"))[USERS][0]
            self.assertNotIn("setState(", added)
            self.assertNotIn("setAllowUserUnlocking(", added)
            self.assertNotRegex(added, r"sleep\(|Delayed|Timer")


if __name__ == "__main__":
    unittest.main()
