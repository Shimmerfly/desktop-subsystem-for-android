"""Tests for host patch 0067: memory is shared on a driver that has it from Vulkan 1.1.

Dozen lists no VK_KHR_external_memory_capabilities, whose calls Vulkan 1.1 has in its core. The
renderer took it for a driver that shares no memory, so the image a guest's app draws into got
memory of its own and the ColorBuffer that is shown stayed black. The rule is
dsx_device_match.h; these check that the renderer uses it.

Memory that is shared may be dedicated to an image. Dozen takes such a handle for nothing but an
image, and the guest left the image out where it asked for a host-visible type, which on a GPU
without memory of its own may be any (the guest's patch 0034)."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
PATCH = next((HERE.parents[2] / "patches" / "gfxstream").glob("0067-*.patch"))
GUEST_PATCH = next((HERE.parents[2] / "patches/mesa/guest").glob("0034-*.patch"))


def lines(patch, sign):
    return "\n".join(l[1:] for l in patch.splitlines()
                     if l.startswith(sign) and not l.startswith(sign * 3))


class PatchTests(unittest.TestCase):
    def setUp(self):
        self.patch = PATCH.read_text(encoding="utf-8")
        self.added = lines(self.patch, "+")
        self.removed = lines(self.patch, "-")

    def test_pr3_vulkan_1_1_has_external_memory_without_the_extension(self):
        self.assertIn("dsx::instanceHasExternalMemory(", self.added)

    def test_pr3_an_extension_that_is_not_listed_is_never_enabled(self):
        self.assertIn("return mInstanceListsExternalMemoryCapabilities;", self.added)

    def test_pr3_no_empty_name_goes_with_a_handle(self):
        self.assertEqual(self.removed.count('L"",'), 2)
        self.assertNotIn('L""', self.added)

    def test_nfr5_only_an_apps_stream_is_refused_memory_nobody_shares(self):
        self.assertIn("!dsx::ofTheSystem()", self.added)

    def test_pr3_a_refused_import_says_what_the_driver_compared(self):
        self.assertIn("dsaSayRefusedImport(importCbInfoPtr->colorBuffer, result,", self.added)

    def test_pr3_the_guest_names_the_image_of_a_color_buffers_memory_for_every_type(self):
        guest = GUEST_PATCH.read_text(encoding="utf-8")
        added = lines(guest, "+")
        self.assertIn("shouldPassThroughDedicatedAllocInfo |= isColorBufferMemory", added)
        # After the line that leaves the image out for a host-visible type.
        self.assertLess(guest.index("&= !requestedMemoryIsHostVisible;"),
                        guest.index("|= isColorBufferMemory"))
        self.assertEqual(lines(guest, "-"), "")

    def test_pr3_the_patch_changes_only_how_memory_is_shared(self):
        files = re.findall(r"^diff --git a/(\S+) ", self.patch, flags=re.M)
        self.assertEqual(files, ["host/vulkan/VkCommonOperations.cpp",
                                 "host/vulkan/VkCommonOperations.h",
                                 "host/vulkan/VkDecoderGlobalState.cpp"])


if __name__ == "__main__":
    unittest.main()
