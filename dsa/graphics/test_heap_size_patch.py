"""Tests for host patch 0051: each memory heap goes to the guest at the size the driver reports.

gfxstream reported every heap over 2 GiB as 2 GiB. On the owner's PC (Intel Arc, one 17.96 GiB
heap) a guest app saw 2 GiB for all of its memory, and 3DMark Wild Life at a 4090x2300 window
stopped with "Could not get memory for an image!". The rule is dsa_host_memory_view.h, tested in
tests/host_memory_view_test.cpp; these check that the renderer uses it."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
PATCH = next((HERE / "patches").glob("0051-*.patch"))
HEADER = HERE / "include" / "dsa_host_memory_view.h"


def read(path):
    return path.read_text(encoding="utf-8")


class HeapSizeTests(unittest.TestCase):
    def setUp(self):
        self.patch = read(PATCH)

    def test_pr3_the_renderer_no_longer_cuts_a_heap_to_2_gib(self):
        removed = "\n".join(l[1:] for l in self.patch.splitlines()
                            if l.startswith("-") and not l.startswith("---"))
        added = "\n".join(l[1:] for l in self.patch.splitlines()
                          if l.startswith("+") and not l.startswith("+++"))
        self.assertIn("kMaxSafeHeapSize", removed)
        self.assertNotIn("kMaxSafeHeapSize", added)
        self.assertIn("dsa::guestHeapBytes(mHostMemoryProperties.memoryHeaps[i].size)", added)
        self.assertIn('#include "dsa_host_memory_view.h"', added)

    def test_pr3_the_patch_changes_only_the_heap_sizes(self):
        files = re.findall(r"^diff --git a/(\S+) ", self.patch, flags=re.M)
        self.assertEqual(files, ["host/vulkan/VkEmulatedPhysicalDeviceMemory.cpp"])

    def test_pr3_the_rule_keeps_real_heaps_and_replaces_impossible_ones(self):
        header = read(HEADER)
        self.assertIn("kImplausibleHeapBytes = uint64_t(1) << 48", header)
        self.assertIn("kFallbackHeapBytes = uint64_t(2) << 30", header)
        self.assertIn("hostBytes == 0 || hostBytes >= kImplausibleHeapBytes", header)

    def test_pr3_the_fetch_applies_0051_after_0050(self):
        self.assertIn(" 0050 0051", read(HERE / "host" / "fetch.sh"))
        fetch = read(HERE / "host" / "fetch.ps1")
        self.assertLess(fetch.index('"0050-*.patch"'), fetch.index('"0051-*.patch"'))

    def test_pr3_the_header_test_runs_with_the_others(self):
        self.assertIn("host_memory_view_test.cpp", read(HERE / "tests" / "test.sh"))


if __name__ == "__main__":
    unittest.main()
