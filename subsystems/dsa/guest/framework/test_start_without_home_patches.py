"""Tests for the framework patch that ends the start of Android without waiting for home, which nobody
sees."""

import unittest

from test_services_beside_patches import ANDROIDS, SERVER, changes, patch

AM = "services/core/java/com/android/server/am/"
WM = "services/core/java/com/android/server/wm/"
ACTIVITIES = AM + "ActivityManagerService.java"
TASKS = WM + "ActivityTaskManagerService.java"
SUPERVISOR = WM + "ActivityTaskSupervisor.java"
DISPLAY = WM + "DisplayContent.java"


def part(text, path):
    """The patch's part for `path`."""
    start = text.index(f"+++ b/{path}")
    end = text.find("\ndiff --git ", start)
    return text[start:] if end < 0 else text[start:end]


class StartWithoutHomePatchTests(unittest.TestCase):
    def test_nfr4_both_versions_make_the_same_change(self):
        both = [changes(patch(android, "0066")) for android in ANDROIDS]
        self.assertEqual(both[0], both[1])
        self.assertEqual(set(both[0]), {ACTIVITIES, TASKS, SUPERVISOR, DISPLAY, SERVER})

    def test_nfr4_the_start_ends_only_after_the_last_service_has_started(self):
        for android in ANDROIDS:
            server = part(patch(android, "0066"), SERVER)
            self.assertLess(server.index("             startApexServices(t);"),
                            server.index("+            mActivityManagerService.finishBootingWithoutHome();"))

    def test_nfr4_the_start_ends_once_and_the_way_android_ends_it(self):
        for android in ANDROIDS:
            text = patch(android, "0066")
            tasks = changes(text)[TASKS][0]
            self.assertLess(tasks.index("if (isBooting()) {"), tasks.index("mTaskSupervisor.checkFinishBootingLocked();"))
            # Android's own method is only opened to its package.
            self.assertEqual([line.strip() for line in changes(text)[SUPERVISOR]],
                             ["void checkFinishBootingLocked() {", "private void checkFinishBootingLocked() {"])

    def test_nfr4_only_a_started_android_shows_its_screen_without_a_picture(self):
        for android in ANDROIDS:
            added, removed = changes(patch(android, "0066"))[DISPLAY]
            self.assertIn("if (mWmService.mSystemBooted) {", added)
            self.assertEqual(removed, "")


if __name__ == "__main__":
    unittest.main()
