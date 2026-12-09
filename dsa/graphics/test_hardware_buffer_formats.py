"""Tests for guest Mesa patch 0021 and the check that the guest Vulkan driver describes each gralloc
buffer in the format of its host ColorBuffer (check-hardware-buffer-formats.py).

The pinned driver described a BGRA_8888 buffer as VK_FORMAT_UNDEFINED with no external format,
although its ColorBuffer is BGRA. ANGLE refused an EGL image of it (EGL_BAD_PARAMETER), and
SurfaceFlinger, which could not make a texture of the mouse pointer's sprite, ended at every
boot that had a mouse: the published build's SurfaceFlinger treats such a buffer as fatal."""

import importlib.util
import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
PATCH = next((HERE / "patches/guest/mesa").glob("0021-*.patch"))
HEADER = HERE / "include/dsa_shared_color_buffer.h"
BUILD = HERE / "build.sh"

SPEC = importlib.util.spec_from_file_location(
    "check_hardware_buffer_formats", HERE / "check-hardware-buffer-formats.py"
)
check = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(check)

# The format switch of getAndroidHardwareBufferPropertiesANDROID at the pinned Mesa revision
# (224e91e39836d3ca31f80df2e0379e55c70574f8, src/gfxstream/guest/vulkan_enc/
# AndroidHardwareBuffer.cpp), which no earlier DSA patch changes.
PINNED_DRIVER = """\
VkResult getAndroidHardwareBufferPropertiesANDROID(
    gfxstream::Gralloc* grallocHelper, const AHardwareBuffer* buffer,
    VkAndroidHardwareBufferPropertiesANDROID* pProperties) {
    VkAndroidHardwareBufferFormatPropertiesANDROID* ahbFormatProps =
        vk_find_struct(pProperties, ANDROID_HARDWARE_BUFFER_FORMAT_PROPERTIES_ANDROID);

    const auto format = grallocHelper->getFormat(buffer);
    if (ahbFormatProps) {
        switch (format) {
            case AHARDWAREBUFFER_FORMAT_R8_UNORM:
                ahbFormatProps->format = VK_FORMAT_R8_UNORM;
                ahbFormatProps->externalFormat = DRM_FORMAT_R8;
                break;
            case AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM:
                ahbFormatProps->format = VK_FORMAT_R8G8B8A8_UNORM;
                ahbFormatProps->externalFormat = DRM_FORMAT_ABGR8888;
                break;
            case AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM:
                ahbFormatProps->format = VK_FORMAT_R8G8B8A8_UNORM;
                ahbFormatProps->externalFormat = DRM_FORMAT_XBGR8888;
                break;
            case AHARDWAREBUFFER_FORMAT_R8G8B8_UNORM:
                ahbFormatProps->format = VK_FORMAT_R8G8B8_UNORM;
                ahbFormatProps->externalFormat = DRM_FORMAT_BGR888;
                break;
            case AHARDWAREBUFFER_FORMAT_R5G6B5_UNORM:
                ahbFormatProps->format = VK_FORMAT_R5G6B5_UNORM_PACK16;
                ahbFormatProps->externalFormat = DRM_FORMAT_RGB565;
                break;
            case AHARDWAREBUFFER_FORMAT_R16G16B16A16_FLOAT:
                ahbFormatProps->format = VK_FORMAT_R16G16B16A16_SFLOAT;
                ahbFormatProps->externalFormat = DRM_FORMAT_ABGR16161616F;
                break;
            case AHARDWAREBUFFER_FORMAT_R10G10B10A2_UNORM:
                ahbFormatProps->format = VK_FORMAT_A2B10G10R10_UNORM_PACK32;
                ahbFormatProps->externalFormat = DRM_FORMAT_ABGR2101010;
                break;
            case AHARDWAREBUFFER_FORMAT_D16_UNORM:
                ahbFormatProps->format = VK_FORMAT_D16_UNORM;
                ahbFormatProps->externalFormat = DRM_FORMAT_D16_UNORM;
                break;
            case AHARDWAREBUFFER_FORMAT_S8_UINT:
                ahbFormatProps->format = VK_FORMAT_S8_UINT;
                ahbFormatProps->externalFormat = DRM_FORMAT_S8_UINT;
                break;
            default:
                ahbFormatProps->format = VK_FORMAT_UNDEFINED;
                ahbFormatProps->externalFormat = DRM_FORMAT_INVALID;
        }
"""


def read(path):
    return path.read_text(encoding="utf-8").replace("\r\n", "\n")


def patched(source, patch):
    """`source` with the patch's one hunk applied: its context and removed lines replaced by
    its context and added lines."""
    hunk = patch.split("\n@@", 1)[1].split("\n", 1)[1]
    before, after = [], []
    for line in hunk.splitlines():
        if line.startswith("+"):
            after.append(line[1:])
        elif line.startswith("-"):
            before.append(line[1:])
        elif line.startswith(" "):
            before.append(line[1:])
            after.append(line[1:])
    old = "\n".join(before) + "\n"
    assert source.count(old) == 1, "the patch's context is not in the pinned driver once"
    return source.replace(old, "\n".join(after) + "\n")


class HardwareBufferFormatTests(unittest.TestCase):
    def test_pr3_the_pinned_driver_leaves_a_bgra_buffer_without_a_format(self):
        found = check.problems(PINNED_DRIVER, read(HEADER))
        self.assertEqual(len(found), 1, found)
        self.assertIn("B8G8R8A8_UNORM", found[0])
        self.assertIn("VK_FORMAT_UNDEFINED", found[0])
        self.assertIn("VK_FORMAT_B8G8R8A8_UNORM", found[0])

    def test_pr3_the_patched_driver_describes_every_buffer_in_its_color_buffers_format(self):
        source = patched(PINNED_DRIVER, read(PATCH))
        self.assertEqual(check.problems(source, read(HEADER)), [])
        self.assertEqual(check.driver_formats(source)["B8G8R8A8_UNORM"], "VK_FORMAT_B8G8R8A8_UNORM")

    def test_pr3_a_bgra_buffer_has_the_drm_format_minigbm_gives_it(self):
        added = [l[1:].strip() for l in read(PATCH).splitlines() if l.startswith("+") and not l.startswith("+++")]
        self.assertIn("case GFXSTREAM_AHB_FORMAT_B8G8R8A8_UNORM:", added)
        self.assertIn("ahbFormatProps->format = VK_FORMAT_B8G8R8A8_UNORM;", added)
        self.assertIn("ahbFormatProps->externalFormat = DRM_FORMAT_ARGB8888;", added)
        # The ColorBuffer every process opens for such a buffer is BGRA.
        formats, _ = check.color_buffer_formats(read(HEADER))
        self.assertEqual(formats["AR24"], 0x80E1)

    def test_pr3_every_buffer_format_with_a_color_buffer_format_of_its_own_is_checked(self):
        formats, default = check.color_buffer_formats(read(HEADER))
        self.assertEqual(default, 0x1908)
        # XRGB8888 has no AHardwareBuffer format: Android allocates no such buffer.
        own = set(formats) - {"XR24"}
        self.assertLessEqual(own, set(check.AHB_DRM_FORMATS.values()))
        for gl in set(formats.values()) | {default}:
            self.assertIn(gl, check.GL_VULKAN_FORMATS, f"{gl:#x}")

    def test_pr3_the_build_checks_the_driver_after_fetching_and_before_compiling_it(self):
        script = read(BUILD)
        fetch = script.index('"$root/dsa/graphics/fetch.sh" "$scratch/gfxstream"')
        run = script.index('uv run -q "$root/dsa/graphics/check-hardware-buffer-formats.py" "$scratch/mesa3d"')
        meson = script.index("meson setup")
        self.assertLess(fetch, run)
        self.assertLess(run, meson)
        self.assertNotRegex(script[run:meson], r"\|\| true")

    def test_pr3_the_check_reads_the_driver_the_patches_made(self):
        self.assertEqual(check.DRIVER.as_posix(), "src/gfxstream/guest/vulkan_enc/AndroidHardwareBuffer.cpp")
        self.assertIn(f"+++ b/{check.DRIVER.as_posix()}", read(PATCH))


if __name__ == "__main__":
    unittest.main()
