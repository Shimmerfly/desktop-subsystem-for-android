"""Tests for host patch 0064: a guest's call of a function the host's driver lacks fails alone.

The decoder calls through a table of the driver's functions, and one the driver lacks is an empty
entry: the call ended the renderer, and every app's pictures with it. The calls themselves are tested
in dsx/hal/graphics/renderer/missing_function_test.cpp, which runs after the renderer is built. These
check that every table a guest's calls go through has none empty."""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
PATCH = next((ROOT / "patches/gfxstream").glob("0064-*.patch"))
RENDERER = ROOT / "dsx/hal/graphics/renderer"


def added(name):
    """The lines the patch adds to one file."""
    text = PATCH.read_text(encoding="utf-8")
    part = next(p for p in text.split("diff --git ") if p.startswith(f"a/{name} "))
    return "\n".join(l[1:] for l in part.splitlines()
                     if l.startswith("+") and not l.startswith("+++"))


class MissingFunctionPatchTests(unittest.TestCase):
    def test_nfr5_the_tables_of_a_guests_instance_and_device_have_no_empty_entry(self):
        state = added("host/vulkan/VkDecoderGlobalState.cpp")
        self.assertIn("refuse_missing_functions(dispatch_VkInstance(boxed), sayMissingFunction);", state)
        self.assertIn("refuse_missing_functions(dispatch, sayMissingFunction);", state)
        # A device the host does not know has a table as well.
        self.assertIn("return dispatchOfNothing();", added("host/vulkan/VulkanBoxedHandles.cpp"))

    def test_nfr5_every_function_is_named_by_its_own_name(self):
        table = added("host/vulkan/cereal/common/goldfish_vk_dispatch.cpp")
        entries = re.findall(r'refuse_if_missing<&VulkanDispatch::(\w+)>\(\s*out, "(\w+)"\);', table)
        self.assertEqual(len(entries), table.count("refuse_if_missing<"))
        self.assertGreater(len(entries), 380)
        self.assertEqual([entry for entry, name in entries if entry != name], [])

    def test_nfr5_the_fetch_applies_0064_after_0063(self):
        self.assertIn(" 0063 0064", (RENDERER / "fetch.sh").read_text(encoding="utf-8"))
        fetch = (RENDERER / "fetch.ps1").read_text(encoding="utf-8")
        self.assertLess(fetch.index('"0063-*.patch"'), fetch.index('"0064-*.patch"'))


if __name__ == "__main__":
    unittest.main()
