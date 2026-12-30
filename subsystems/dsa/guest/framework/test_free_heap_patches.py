"""Tests for the framework patch that has the processes give back free heap when the screen goes
off (0039, in services.jar), and Android's own processes their caches with it (0064), and for those
that have each process do it after its collection (0073, in framework.jar) and wholly (0072, in
libandroid_runtime.so).

A process keeps the pages its heaps have freed until the activity manager asks it to collect its
garbage, which it did only for one that goes to the background. Whether the patch applies to the
pinned source is checked by .github/scripts/framework/check-patches.sh in the framework build;
these tests check what it changes."""

import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
VERSIONS = ("android16", "android17")


def patch(android, number="0039"):
    found = list((HERE / "patches/frameworks/base" / android).glob(f"{number}-*.patch"))
    assert len(found) == 1, android
    text = found[0].read_text(encoding="utf-8").replace("\r\n", "\n")
    return text[text.index("\n---\n") + 5:]


def lines(text, marker):
    return [line[1:].strip() for line in text.splitlines()
            if line.startswith(marker) and not line.startswith(marker * 3)]


class FreeHeapPatchTests(unittest.TestCase):
    def test_nfr1_both_releases_get_the_same_change_and_nothing_is_removed(self):
        self.assertEqual(lines(patch("android16"), "+"), lines(patch("android17"), "+"))
        for android in VERSIONS:
            self.assertEqual(lines(patch(android), "-"), [], android)

    def test_nfr1_every_process_is_asked_once_as_the_screen_goes_off(self):
        for android in VERSIONS:
            added = "\n".join(lines(patch(android), "+"))
            self.assertIn("if (!isAwake && mBooted) {\nmAppProfiler.dsaLetGoOfFreeHeapLocked();", added, android)
            self.assertIn("forEachLruProcessesLOSP(false, app -> {", added, android)
            # An event asks it, and nothing asks again after a while.
            for word in ("sendMessageDelayed", "postDelayed", "sendMessageAtTime"):
                self.assertNotIn(word, added, android)

    def test_nfr1_a_frozen_process_is_left_alone(self):
        for android in VERSIONS:
            self.assertIn("if (!app.isFrozen()) {\nperformAppGcLPf(app);", "\n".join(lines(patch(android), "+")),
                          android)

    def test_nfr1_androids_own_processes_drop_their_caches_first(self):
        self.assertEqual(lines(patch("android16", "0064"), "+"), lines(patch("android17", "0064"), "+"))
        for android in VERSIONS:
            text = patch(android, "0064")
            self.assertEqual(lines(text, "-"), [], android)
            added = "\n".join(lines(text, "+"))
            # The flag has performAppGcLPf send scheduleLowMemory; the call that was there follows,
            # and gives back what the caches held.
            self.assertIn("if ((app.info.flags & ApplicationInfo.FLAG_SYSTEM) != 0) {", added, android)
            self.assertIn("app.mProfile.setReportLowMemory(true);\nperformAppGcLPf(app);\n}", added, android)
            self.assertRegex(text, r"\+                        \}\n                         performAppGcLPf\(app\);", android)

    def test_nfr1_a_process_gives_back_its_heap_after_the_collection_and_its_finalizers(self):
        self.assertEqual(lines(patch("android16", "0073"), "+"), lines(patch("android17", "0073"), "+"))
        for android in VERSIONS:
            text = patch(android, "0073")
            added = "\n".join(lines(text, "+"))
            steps = ["Runtime.getRuntime().gc();", "System.runFinalization();", "purgePendingResources();",
                     '}, "DsaFreeHeap").start();']
            places = [added.index(step) for step in steps]
            self.assertEqual(places, sorted(places), android)
            # The main thread waits for none of them, and a process without room for a thread goes on.
            self.assertLess(added.index("new Thread(() -> {"), places[0], android)
            self.assertIn("} catch (OutOfMemoryError e) {", added, android)
            self.assertIn("Process.THREAD_PRIORITY_DEFAULT + 4 * Process.THREAD_PRIORITY_LESS_FAVORABLE);", added,
                          android)
            # The request that the purge came too early for is gone from where the main thread is idle.
            self.assertIn("doGcIfNeeded();\npurgePendingResources();", "\n".join(lines(text, "-")), android)
            for word in ("postDelayed", "sendMessageDelayed", "sleep("):
                self.assertNotIn(word, added, android)
            # Caches that were dropped are collected also right after another collection.
            self.assertIn("if (mH.hasMessages(H.GC_WHEN_IDLE)) {\nmDsaDroppedCaches = true;\n} else {", added, android)
            self.assertIn("final boolean collects = mDsaDroppedCaches\n||", added, android)

    def test_nfr4_the_main_thread_never_has_the_long_purge(self):
        self.assertEqual(lines(patch("android16", "0072"), "+"), lines(patch("android17", "0072"), "+"))
        for android in VERSIONS:
            text = patch(android, "0072")
            self.assertIn("mallopt(gettid() == getpid() ? M_PURGE : M_PURGE_ALL, 0);", lines(text, "+"), android)
            # Neither file of the build may need the other: no method is registered or declared.
            self.assertNotIn("JNINativeMethod", "\n".join(lines(text, "+")), android)
            self.assertNotIn("native void", "\n".join(lines(patch(android, "0073"), "+")), android)


if __name__ == "__main__":
    unittest.main()
