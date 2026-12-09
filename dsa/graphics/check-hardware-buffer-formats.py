# /// script
# requires-python = ">=3.10"
# dependencies = []
# ///
"""Checks that the guest Vulkan driver describes each gralloc buffer in the format of its ColorBuffer.

Every process that uses a gralloc buffer opens the same host ColorBuffer for it, in the format
dsa_shared_color_buffer_gl_format gives the buffer's DRM format. The guest driver tells an app
(ANGLE, for every GL app and SurfaceFlinger) which Vulkan format the buffer has in
getAndroidHardwareBufferPropertiesANDROID, and the image the app makes in that format is bound
to the ColorBuffer's memory. A buffer the driver describes in another format, or as
VK_FORMAT_UNDEFINED with no external format, cannot be imported: ANGLE refuses an EGL image of
it, and a SurfaceFlinger that treats a buffer it cannot wrap as fatal ends, and Android's whole
user space with it. The mouse pointer's sprite is a BGRA_8888 buffer, which the driver once did
not describe, so every boot with a mouse ended that way. This check reads the driver's source
after fetch.sh patched it, so the build stops before an image is made from it.

    uv run dsa/graphics/check-hardware-buffer-formats.py .scratch/gfxstream/mesa3d
"""

import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
HEADER = HERE / "include" / "dsa_shared_color_buffer.h"
DRIVER = Path("src/gfxstream/guest/vulkan_enc/AndroidHardwareBuffer.cpp")


def fourcc(code):
    return code.ljust(4)


# The DRM format minigbm writes into a gralloc handle for each AHardwareBuffer format the
# shared ColorBuffer has a format of its own for (minigbm's cros_gralloc_convert_format).
AHB_DRM_FORMATS = {
    "R8G8B8A8_UNORM": fourcc("AB24"),
    "R8G8B8X8_UNORM": fourcc("XB24"),
    "R8G8B8_UNORM": fourcc("BG24"),
    "R5G6B5_UNORM": fourcc("RG16"),
    "B8G8R8A8_UNORM": fourcc("AR24"),
    "R16G16B16A16_FLOAT": fourcc("AB4H"),
    "R10G10B10A2_UNORM": fourcc("AB30"),
    "R8_UNORM": fourcc("R8"),
}

# The Vulkan format the host makes a ColorBuffer of each internal format in, which the image the
# guest binds to the ColorBuffer's memory must have.
GL_VULKAN_FORMATS = {
    0x1908: "VK_FORMAT_R8G8B8A8_UNORM",  # GL_RGBA
    0x80E1: "VK_FORMAT_B8G8R8A8_UNORM",  # GL_BGRA_EXT
    0x1907: "VK_FORMAT_R8G8B8_UNORM",  # GL_RGB
    0x8D62: "VK_FORMAT_R5G6B5_UNORM_PACK16",  # GL_RGB565
    0x881A: "VK_FORMAT_R16G16B16A16_SFLOAT",  # GL_RGBA16F
    0x6AF9: "VK_FORMAT_A2B10G10R10_UNORM_PACK32",  # GL_BGR10_A2_ANGLEX
    0x8229: "VK_FORMAT_R8_UNORM",  # GL_R8
}


def color_buffer_formats(header):
    """The internal format dsa_shared_color_buffer_gl_format gives each DRM format, and the one
    it gives any other (its default)."""
    header = header.replace("\r\n", "\n")
    body = header.split("dsa_shared_color_buffer_gl_format(uint32_t drm_fourcc)", 1)[1]
    body = body.split("\n}\n", 1)[0]
    formats = {}
    pending = []
    default = None
    for line in body.splitlines():
        line = line.strip()
        case = re.match(r"case DSA_FOURCC\('(.)', '(.)', '(.)', '(.)'\):", line)
        if case:
            pending.append("".join(case.groups()))
            continue
        if line.startswith("default:"):
            pending.append(None)
            continue
        value = re.match(r"return (0x[0-9A-Fa-f]+);", line)
        if value:
            for code in pending:
                if code is None:
                    default = int(value.group(1), 16)
                else:
                    formats[code] = int(value.group(1), 16)
            pending = []
    return formats, default


def driver_formats(source):
    """The Vulkan format getAndroidHardwareBufferPropertiesANDROID describes each AHardwareBuffer
    format in, by the format's name without its prefix."""
    source = source.replace("\r\n", "\n")
    body = source.split("getAndroidHardwareBufferPropertiesANDROID(", 1)[1]
    body = body.split("default:", 1)[0]
    formats = {}
    pending = []
    for line in body.splitlines():
        line = line.strip()
        case = re.match(r"case (?:AHARDWAREBUFFER_FORMAT_|GFXSTREAM_AHB_FORMAT_)(\w+):", line)
        if case:
            pending.append(case.group(1))
            continue
        value = re.match(r"ahbFormatProps->format = (VK_FORMAT_\w+);", line)
        if value:
            for name in pending:
                formats[name] = value.group(1)
            pending = []
    return formats


def problems(source, header):
    """Each AHardwareBuffer format the driver describes in another format than its ColorBuffer's."""
    found = []
    described = driver_formats(source)
    gl_formats, default = color_buffer_formats(header)
    for name, drm in AHB_DRM_FORMATS.items():
        gl = gl_formats.get(drm, default)
        expected = GL_VULKAN_FORMATS.get(gl)
        if expected is None:
            found.append(f"{name} (DRM {drm.strip()}) gets ColorBuffer format {gl:#x}, "
                         "which this check does not know the Vulkan format of")
            continue
        actual = described.get(name, "VK_FORMAT_UNDEFINED")
        if actual != expected:
            found.append(f"the guest driver describes a {name} buffer (DRM {drm.strip()}) as {actual}, "
                         f"but its ColorBuffer ({gl:#x}) is {expected}: no app can import it, "
                         "and SurfaceFlinger ends on the first such buffer it cannot wrap")
    return found


def main(argv):
    if len(argv) != 2:
        print("usage: check-hardware-buffer-formats.py MESA_TREE", file=sys.stderr)
        return 2
    source = (Path(argv[1]) / DRIVER).read_text(encoding="utf-8")
    header = HEADER.read_text(encoding="utf-8")
    found = problems(source, header)
    for problem in found:
        print(f"error: {problem}", file=sys.stderr)
    if not found:
        print(f"the guest driver describes all {len(AHB_DRM_FORMATS)} buffer formats in their ColorBuffer's format")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
