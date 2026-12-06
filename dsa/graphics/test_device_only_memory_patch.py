"""Tests for host patch 0052: a device-local memory type an app need not map.

Memory an app never maps must not take the graphics memory the host shares with the guest. A
driver that reports every device-local type host visible left the guest no other type, so the
renderer adds one, device local and nothing else, and allocates its memory as memory only the
GPU sees. The rule is dsa_host_memory_view.h, tested in tests/host_memory_view_test.cpp; these
check that the renderer uses it everywhere a memory type index or mask crosses to the guest."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
PATCH = next((HERE / "patches").glob("0052-*.patch"))


def read(path):
    return path.read_text(encoding="utf-8")


def added(name):
    text = read(PATCH)
    for part in re.split(r"^diff --git ", text, flags=re.M):
        if part.startswith(f"a/{name} "):
            return "\n".join(l[1:] for l in part.splitlines()
                             if l.startswith("+") and not l.startswith("+++"))
    raise AssertionError(f"{PATCH.name} does not change {name}")


class DeviceOnlyMemoryTests(unittest.TestCase):
    def test_pr7_the_patch_changes_the_memory_view_and_the_allocation(self):
        files = re.findall(r"^diff --git a/(\S+) ", read(PATCH), flags=re.M)
        self.assertEqual(files, ["host/vulkan/VkEmulatedPhysicalDeviceMemory.cpp",
                                 "host/vulkan/VkEmulatedPhysicalDeviceMemory.h",
                                 "host/vulkan/VkDecoderGlobalState.cpp"])

    def test_pr7_the_guest_list_gets_the_type_and_both_index_maps_follow(self):
        view = added("host/vulkan/VkEmulatedPhysicalDeviceMemory.cpp")
        self.assertIn("dsa::planDeviceOnlyType(", view)
        self.assertIn("dsa::insertDeviceOnlyType(mGuestMemoryProperties.memoryTypes", view)
        self.assertIn("dsa::hostIndexOfGuestType(guest, mDsaDeviceOnly)", view)
        self.assertIn("dsa::guestIndexOfHostType(host, mDsaDeviceOnly)", view)
        # The ColorBuffer's type moves with the others.
        self.assertIn("mHostToGuestMemoryTypeIndexMap[hostColorBufferMemoryTypeIndex]", view)
        # The AHB type gfxstream may add keeps its place.
        self.assertIn("VulkanUseDedicatedAhbMemoryType.enabled ? VK_MAX_MEMORY_TYPES - 1", view)

    def test_pr7_memory_requirements_offer_the_device_only_type(self):
        view = added("host/vulkan/VkEmulatedPhysicalDeviceMemory.cpp")
        self.assertIn("hostMemoryTypeBits & (1u << mDsaDeviceOnly.hostSource)", view)
        self.assertIn("guestMemoryTypeBits |= 1u << mDsaDeviceOnly.guestIndex;", view)

    def test_pr7_device_only_memory_is_never_host_visible_on_the_host(self):
        allocate = added("host/vulkan/VkDecoderGlobalState.cpp")
        self.assertIn("isDsaDeviceOnlyGuestMemoryType(localAllocInfo.memoryTypeIndex)", allocate)
        self.assertIn("memoryPropertyFlags &= ~(VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT", allocate)
        # The flags are taken off right where they are read from the host type, before anything
        # uses them: a grant and a host mapping both follow hostVisible, which comes from
        # memoryPropertyFlags further down.
        text = read(PATCH)
        hunk = text[text.index("const bool dsaDeviceOnly ="):]
        self.assertLess(hunk.index(" memoryPropertyFlags = hostMemoryInfo.memoryType.propertyFlags;"),
                        hunk.index("if (dsaDeviceOnly) {"))
        self.assertNotIn("hostVisible", hunk[:hunk.index("if (dsaDeviceOnly) {")])

    def test_pr7_an_imports_host_index_is_not_mapped_again(self):
        allocate = added("host/vulkan/VkDecoderGlobalState.cpp")
        self.assertIn("const bool dsaHostIndex = importCbInfoPtr || importBufferInfoPtr;", allocate)
        self.assertIn("getHostMemoryInfoFromHostMemoryTypeIndex(", allocate)
        self.assertIn("getHostMemoryInfoFromGuestMemoryTypeIndex(", allocate)

    def test_pr7_the_header_answers_which_guest_type_is_device_only(self):
        header = added("host/vulkan/VkEmulatedPhysicalDeviceMemory.h")
        self.assertIn("bool isDsaDeviceOnlyGuestMemoryType(uint32_t guestMemoryTypeIndex) const", header)
        self.assertIn("dsa::DeviceOnlyType mDsaDeviceOnly;", header)

    def test_pr7_the_fetch_applies_0052_after_0051(self):
        self.assertIn(" 0051 0052", read(HERE / "host" / "fetch.sh"))
        fetch = read(HERE / "host" / "fetch.ps1")
        self.assertLess(fetch.index('"0051-*.patch"'), fetch.index('"0052-*.patch"'))


if __name__ == "__main__":
    unittest.main()
