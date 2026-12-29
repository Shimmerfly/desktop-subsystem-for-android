"""Tests for host patch 0063: a task window's display ID for frames without a secure layer.

The hwcomposer posts a frame known to hold no secure layer to the task's display with 64 added
(dsx/hal/graphics/include/dsx_display_id.h), so the renderer must make displays up to 127."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
RENDERER = ROOT / "dsx/hal/graphics/renderer"
PATCH = next((ROOT / "patches" / "gfxstream").glob("0063-*.patch"))


def read(path):
    return path.read_text(encoding="utf-8").replace("\r\n", "\n")


def define(name):
    text = read(ROOT / "dsx/hal/graphics/include/dsx_display_id.h")
    return int(re.search(rf"^#define {name} (\d+)u$", text, flags=re.M).group(1))


class SecureDisplayPatchTests(unittest.TestCase):
    def test_fr45_the_renderer_makes_every_display_the_hwcomposer_names(self):
        most = int(re.search(r"^\+static constexpr uint32_t kDsaMaxDisplays = (\d+);", read(PATCH), flags=re.M).group(1))
        tasks, word = define("DSX_MAX_TASK_DISPLAYS"), define("DSX_DISPLAY_NO_SECURE_LAYER")
        self.assertEqual(tasks & word, 0, "the word is a bit no task's display has")
        self.assertGreater(most, tasks | word)

    def test_fr45_each_presentation_goes_by_the_tasks_display(self):
        for name in ("dsx_gfx_display.mingw.cpp", "dsx_gfx_display_presenter.cpp"):
            source = read(RENDERER / name)
            hook = source[source.index("int hooked_set_display_color_buffer("):]
            hook = hook[:hook.index("\n}\n")]
            self.assertLess(hook.index("frame.shown_as = display_id;"),
                            hook.index("display_id = DSX_TASK_DISPLAY(display_id);"), name)
            self.assertLess(hook.index("display_id = DSX_TASK_DISPLAY(display_id);"),
                            hook.index("pending.find(display_id)"), name)

    def test_fr45_an_exported_image_never_holds_frames_of_both_kinds(self):
        source = read(RENDERER / "dsx_gfx_display_presenter.cpp")
        present = source[source.index("bool present_dmabuf("):]
        self.assertLess(present.index("if (display.shown_as != frame.shown_as)"),
                        present.index("Slot& slot = display.slots[index];"))

    def test_fr45_the_fetch_applies_0063_after_0062(self):
        self.assertIn(" 0061 0062 0063", read(RENDERER / "fetch.sh"))
        fetch = read(RENDERER / "fetch.ps1")
        self.assertLess(fetch.index('"0062-*.patch"'), fetch.index('"0063-*.patch"'))


if __name__ == "__main__":
    unittest.main()
