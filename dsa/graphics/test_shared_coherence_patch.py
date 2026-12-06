"""Tests for host patch 0054 and guest/mesa 0020: no flush or invalidate of coherent shared memory.

The renderer shows the guest no coherent memory type, so an app that maps host-visible memory
flushes after it writes and invalidates before it reads. For a grant of the graphics memory the
host shares, whose host type is coherent, those calls do nothing on the host, yet each went
there and waited for its answer. The rule is dsa_shared_coherence.h, tested in
tests/shared_coherence_test.cpp; these check that the renderer and the guest driver use it."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
HOST_PATCH = next((HERE / "patches").glob("0054-*.patch"))
GUEST_PATCH = next((HERE / "patches" / "guest" / "mesa").glob("0020-*.patch"))
HEADER = HERE / "include" / "dsa_shared_coherence.h"


def read(path):
    return path.read_text(encoding="utf-8")


def added(patch):
    return "\n".join(l[1:] for l in patch.splitlines()
                     if l.startswith("+") and not l.startswith("+++"))


def removed(patch):
    return [l for l in patch.splitlines() if l.startswith("-") and not l.startswith("---")]


class HostPatchTests(unittest.TestCase):
    def setUp(self):
        self.patch = read(HOST_PATCH)

    def test_pr7_the_renderer_notes_whether_a_grants_host_type_is_coherent(self):
        text = added(self.patch)
        self.assertIn("bool dsaSharedCoherent = false;", text)
        self.assertIn("(memoryPropertyFlags & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT) != 0", text)

    def test_pr7_it_answers_only_a_guest_that_asks(self):
        text = added(self.patch)
        self.assertIn("dsa::answerGrantOffset(info->dsaSharedOffset, *pAddress,", text)
        self.assertEqual(removed(self.patch), ["-            *pAddress = info->dsaSharedOffset;"])

    def test_pr7_the_patch_changes_only_the_grant_answer(self):
        files = re.findall(r"^diff --git a/(\S+) ", self.patch, flags=re.M)
        self.assertEqual(files, ["host/vulkan/VkDecoderGlobalState.cpp",
                                 "host/vulkan/VkDecoderInternalStructs.h"])

    def test_pr7_the_fetch_applies_0054_after_0053(self):
        self.assertIn(" 0053 0054", read(HERE / "host" / "fetch.sh"))
        fetch = read(HERE / "host" / "fetch.ps1")
        self.assertLess(fetch.index('"0053-*.patch"'), fetch.index('"0054-*.patch"'))


class GuestPatchTests(unittest.TestCase):
    def setUp(self):
        self.patch = read(GUEST_PATCH)

    def test_pr7_the_driver_asks_with_every_grant(self):
        text = added(self.patch)
        self.assertIn("*offset = dsa::kGraphicsGrantAsksCoherence;", text)
        # The kernel driver maps the offset alone.
        self.assertIn("*offset = dsa::grantOffset(*offset);", text)
        self.assertLess(text.index("*offset = dsa::grantOffset(*offset);"),
                        text.index("uint8_t* mapped = shared->map(*offset, *length, key);"))
        self.assertIn("if (coherent) dsa::coherentGrants().add(memory);", text)

    def test_pr7_a_freed_grant_is_forgotten(self):
        text = added(self.patch)
        self.assertIn("dsa::coherentGrants().remove(memory);", text)
        self.assertIn("dsa::coherentGrants().remove(staging.memory);", text)

    def test_pr7_flush_and_invalidate_keep_coherent_ranges_in_the_guest(self):
        text = added(self.patch)
        # Once in each of the two calls, before the encoder takes its lock.
        self.assertEqual(text.count(
            "dsa::coherentGrants().dropCoherent(memoryRangeCount, pMemoryRanges, &dsaNeeded)"), 2)
        self.assertEqual(text.count("if (dsaNeeded.empty()) return VK_SUCCESS;"), 2)
        self.assertEqual(text.count("if (!sResourceTracker->usingDirectMapping() &&"), 2)
        self.assertEqual(removed(self.patch), [])

    def test_pr7_the_patch_changes_only_the_driver(self):
        files = re.findall(r"^diff --git a/(\S+) ", self.patch, flags=re.M)
        self.assertEqual(files, ["src/gfxstream/guest/vulkan_enc/ResourceTracker.cpp",
                                 "src/gfxstream/guest/vulkan_enc/VkEncoder.cpp"])


class HeaderTests(unittest.TestCase):
    def test_pr7_the_question_and_the_mark_fit_no_offset(self):
        header = read(HEADER)
        self.assertIn("kGraphicsGrantAsksCoherence = 0x4453414743484552ULL", header)
        self.assertIn("kGraphicsGrantCoherent = 1;", header)
        self.assertIn("kGraphicsGrantAnswerBits = 64 * 1024 - 1;", header)


if __name__ == "__main__":
    unittest.main()
