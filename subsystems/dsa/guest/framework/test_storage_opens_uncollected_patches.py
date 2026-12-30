"""Tests for the framework patch that keeps the start's garbage until the user's storage is open."""

import unittest

from test_services_beside_patches import ANDROIDS, changes, patch

ACTIVITIES = "services/core/java/com/android/server/am/ActivityManagerService.java"
USERS = "services/core/java/com/android/server/am/UserController.java"


class StorageOpensUncollectedPatchTests(unittest.TestCase):
    def test_nfr4_both_versions_make_the_same_change(self):
        both = [changes(patch(android, "0068")) for android in ANDROIDS]
        self.assertEqual(both[0], both[1])
        self.assertEqual(set(both[0]), {ACTIVITIES, USERS})
        # The one line that goes is the collection as Android has booted, which comes later in the same method.
        self.assertEqual(both[0][ACTIVITIES][1].strip(), "DsaStartHeap.release();")
        self.assertEqual(both[0][USERS][1], "")

    def test_nfr1_the_garbage_goes_as_android_has_booted_when_the_storage_does_not_open(self):
        for android in ANDROIDS:
            text = patch(android, "0068")
            # After onBootComplete, which begins the opening where the key is there.
            self.assertLess(text.index("mUserController.scheduleStartProfiles();"),
                            text.index("+            if (!mUserController.isStorageOpening()) {"))

    def test_nfr1_every_end_of_the_opening_collects_the_garbage(self):
        for android in ANDROIDS:
            text = patch(android, "0068")
            users = text[text.index(f"+++ b/{USERS}"):]
            calls = [at for at in range(len(users)) if users.startswith("storageOpeningEnded(userId);", at)]
            # The storage locked again, the user's state is another by now, and the storage is open.
            self.assertEqual(len(calls), 3, android)
            for before, call in zip(("isCeStorageUnlocked(userId)", "STATE_RUNNING_UNLOCKING)) {",
                                     "finishUserUnlocked((UserState) msg.obj);"), calls):
                self.assertLess(users.index(before), call, android)
            ended = users[users.index("private void storageOpeningEnded("):]
            # Cleared first: whoever still sees it set comes before this collection.
            self.assertLess(ended.index("mStorageOpening = false;"), ended.index("DsaStartHeap.release();"))
            self.assertNotRegex(changes(text)[USERS][0], r"sleep\(|Delayed|Timer")


if __name__ == "__main__":
    unittest.main()
