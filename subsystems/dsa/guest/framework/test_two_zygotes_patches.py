"""Tests for the framework patch that lets a zygote start system_server without preloading for the apps."""

import unittest

from test_services_beside_patches import ANDROIDS, changes, patch

ZYGOTE = "core/java/com/android/internal/os/ZygoteInit.java"


class TwoZygotesPatchTests(unittest.TestCase):
    def test_nfr4_system_server_has_what_only_a_preload_gives_it(self):
        for android in ANDROIDS:
            with self.subTest(android=android):
                files = changes(patch(android, "0079"))
                self.assertEqual(set(files), {ZYGOTE})
                words = " ".join(files[ZYGOTE][0].split())
                self.assertIn("} else if (startSystemServer) {", words)
                self.assertIn("preloadSharedLibraries();", words)
                self.assertIn("warmUpJcaProviders();", words)
                # Only Android 17 has the rules, and a process without them takes every change to be on.
                self.assertEqual("preloadCompatConfig();" in words, android == "android17")

    def test_nfr4_a_zygote_that_preloads_does_not_collect_meanwhile_whoever_starts_system_server(self):
        for android in ANDROIDS:
            with self.subTest(android=android):
                added, removed = changes(patch(android, "0079"))[ZYGOTE]
                self.assertIn("if (isPrimaryZygote) {", added)
                self.assertIn("if (startSystemServer) {", removed)
                self.assertNotIn("holdUntilFork", removed)


if __name__ == "__main__":
    unittest.main()
