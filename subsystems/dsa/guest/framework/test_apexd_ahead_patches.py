"""Tests for the framework patch that asks apexd ahead for what system_server's main thread waits for."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
BASE = HERE / "patches/frameworks/base"
ANDROIDS = ("android16", "android17")
SERVER = "services/java/com/android/server/SystemServer.java"
MANAGER = "services/core/java/com/android/server/pm/ApexManager.java"


def patch(android):
    found = list((BASE / android).glob("0055-*.patch"))
    assert len(found) == 1, (android, found)
    return found[0].read_text(encoding="utf-8")


def lines(text, path, sign):
    part = next(part for part in re.split(r"^diff --git ", text, flags=re.M)[1:] if f"+++ b/{path}\n" in part)
    body = part[part.index("\n@@ "):].splitlines()
    return "\n".join(line[1:] for line in body if line.startswith(sign))


class AskApexdAheadPatchTests(unittest.TestCase):
    def test_nfr4_both_versions_ask_alike_and_take_nothing_away(self):
        both = [patch(android) for android in ANDROIDS]
        for path in (SERVER, MANAGER):
            self.assertEqual(lines(both[0], path, "+"), lines(both[1], path, "+"))
            for text in both:
                self.assertEqual(lines(text, path, "-"), "", path)

    def test_nfr4_apexd_is_asked_as_soon_as_there_are_threads_for_it(self):
        for android in ANDROIDS:
            text = patch(android)
            part = text[text.index(f"+++ b/{SERVER}\n"):]
            self.assertLess(part.index(" SystemServerInitThreadPool.start();"), part.index("+            ApexManager"))
            self.assertLess(part.index("+            ApexManager"), part.index(" // SystemConfig init is expensive"))

    def test_nfr4_the_answer_is_waited_for_and_taken_once(self):
        for android in ANDROIDS:
            added = lines(patch(android), MANAGER, "+")
            self.assertIn("mAllAhead.getAndSet(null)", added)
            self.assertIn("return ahead.get();", added)
            # No time: the wait is for the answer alone.
            self.assertIsNone(re.search(r"sleep|TimeUnit|ahead\.get\([^)]|isDone", added))

    def test_nfr5_an_answer_that_did_not_come_is_asked_for_as_before(self):
        for android in ANDROIDS:
            text = patch(android)
            taken = text[text.index("+            final FutureTask<ApexInfo[]> ahead"):]
            self.assertLess(taken.index("+                } catch (ExecutionException e) {"),
                            taken.index("                 return waitForApexService().getAllPackages();"))


if __name__ == "__main__":
    unittest.main()
