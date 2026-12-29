"""Tests for host patch 0062: a render thread waits for the turn of a guest process's call asleep,
and no longer than the guest process lives.

The wait was a loop with no end. A number that went into a dead connection kept one processor core
at full use until the renderer ended. The rule is dsx_sequence_number.h, tested in
tests/sequence_number_test.cpp; these check that the renderer uses it."""

import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
WAIT_PATCH = next((HERE.parents[2] / "patches/gfxstream").glob("0062-*.patch"))
RENDERER = HERE.parents[2] / "dsx/hal/graphics/renderer"


def changed(name):
    """The added and removed lines of one file in the patch."""
    text = WAIT_PATCH.read_text(encoding="utf-8")
    part = next(p for p in text.split("diff --git ") if p.startswith(f"a/{name} "))
    lines = part.splitlines()
    return ([l[1:] for l in lines if l.startswith("+") and not l.startswith("+++")],
            [l[1:] for l in lines if l.startswith("-") and not l.startswith("---")])


class SequenceWaitPatchTests(unittest.TestCase):
    def test_nfr5_a_render_thread_waits_no_longer_than_its_guest_process_lives(self):
        added, removed = changed("host/vulkan/VkDecoder.cpp")
        self.assertIn("                    while ((seqno - seqnoPtr->load(std::memory_order_seq_cst) != 1)) {", removed)
        self.assertIn("                    if (!seqnoPtr->waitFor(seqno)) {", added)
        self.assertIn("                    turn.emplace(*seqnoPtr, seqno);", added)
        added, _ = changed("host/FrameBuffer.cpp")
        self.assertIn("    res->getSequenceNumberPtr()->end();", added)

    def test_nfr5_the_host_fetch_applies_the_wait_patch(self):
        self.assertIn(" 0061 0062 0063", (RENDERER / "fetch.sh").read_text(encoding="utf-8"))
        script = (RENDERER / "fetch.ps1").read_text(encoding="utf-8")
        self.assertLess(script.index('"0061-*.patch"'), script.index('"0062-*.patch"'))


if __name__ == "__main__":
    unittest.main()
