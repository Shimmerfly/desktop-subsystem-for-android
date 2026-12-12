"""Tests for the renderer's count of what each guest device costs beside its allocations.

On the owner's PC (1.0.1-dev.42) the renderer's private memory grew by some 50 MiB more than
its buffers when FLO opened, and no line said what it was. FLO draws with Skia over ANGLE over
the guest's Vulkan, so the renderer makes a Vulkan instance and device on the GPU driver for
FLO's process, and the driver compiles the pipelines ANGLE asks for. Neither is a Vulkan
allocation, so the memory hook never counted them. The hook now notes the renderer's private
memory when a guest process says who it is and when its device's table is filled, and around
every pipeline it makes; the window manager's log names the growth by process. A give-back
also trims the renderer's command pool and compacts every heap while windows are shown."""

import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
HOST = HERE / "host"
WINDOWS = HERE.parent / "host" / "platform" / "windows" / "src"


def read(path):
    return path.read_text(encoding="utf-8")


def function(source, signature):
    body = source[source.index(signature):]
    return body[:body.index("\n}\n")]


class DeviceCostTests(unittest.TestCase):
    def setUp(self):
        self.memory = read(HOST / "dsa_gfx_memory.cpp")
        self.header = read(HOST / "dsa_gfx_backend.h")

    def test_nfr1_pipelines_are_wrapped_and_measured_on_every_device(self):
        wrap = function(self.memory, "void wrap_device_table(VkDevice device, VulkanDispatch* dispatch)")
        self.assertIn("entries.graphics = dispatch->vkCreateGraphicsPipelines;", wrap)
        self.assertIn("entries.compute = dispatch->vkCreateComputePipelines;", wrap)
        self.assertIn("dispatch->vkCreateGraphicsPipelines = counted_graphics_pipelines;", wrap)
        self.assertIn("dispatch->vkCreateComputePipelines = counted_compute_pipelines;", wrap)
        for name in ("counted_graphics_pipelines(", "counted_compute_pipelines("):
            body = function(self.memory, "VKAPI_ATTR VkResult VKAPI_CALL " + name)
            self.assertIn("return create_pipelines(", body)
        # Measured around the driver's calls (a refused pipeline may be tried twice).
        create = function(self.memory, "VkResult create_pipelines(")
        self.assertLess(create.index("const uint64_t before = dsa_gfx_private_bytes();"),
                        create.index("dsa::createPipelines("))
        self.assertLess(create.index("dsa::createPipelines("),
                        create.index("count_pipelines(count, before, dsa_gfx_private_bytes());"))

    def test_nfr1_a_guest_device_is_noted_on_its_own_process_only(self):
        wrap = function(self.memory, "void wrap_device_table(VkDevice device, VulkanDispatch* dispatch)")
        self.assertIn("const uint64_t process = calling_process();", wrap)
        self.assertIn("if (process != 0 && s_counting) {", wrap)
        # The private bytes are read before the lock, never under it.
        self.assertLess(wrap.index("dsa_gfx_private_bytes()"), wrap.index("std::lock_guard"))
        identified = function(self.memory, "void dsa_gfx_memory_process_identified(")
        self.assertIn("cost.identified_private = private_now;", identified)
        forget = function(self.memory, "void dsa_gfx_memory_process_forget(")
        self.assertIn("s_costs.erase(puid);", forget)

    def test_nfr1_the_costs_are_listed_and_the_spare_memory_given_back(self):
        self.assertIn("DSA_GFX_EXPORT size_t dsa_gfx_describe_device_costs(char* out, size_t capacity);",
                      self.header)
        self.assertIn("DSA_GFX_EXPORT int dsa_gfx_give_back_spare(uint64_t* before, uint64_t* after);",
                      self.header)
        listed = function(self.memory, 'extern "C" DSA_GFX_EXPORT size_t dsa_gfx_describe_device_costs(')
        # Nine tab-separated fields, the name last, as core's parse_device_costs reads them.
        self.assertIn('"%llu\\t%u\\t%u\\t%d\\t%lld\\t%u\\t%lld\\t%llu\\t"', listed)
        self.assertIn("text += name;", listed)
        given = function(self.memory, 'extern "C" DSA_GFX_EXPORT int dsa_gfx_give_back_spare(')
        self.assertIn("emu->trimCommandPool();", given)
        self.assertIn("dsa_gfx_compact_heaps();", given)

    def test_nfr1_the_renderer_process_uses_both(self):
        # dsa-gfx links the renderer and hands the adapter its entry points as a table.
        entries = read(HERE / "host" / "sys" / "src" / "lib.rs")
        self.assertIn("describe_device_costs: dsa_gfx_describe_device_costs,", entries)
        self.assertIn("give_back_spare: dsa_gfx_give_back_spare,", entries)
        adapter = read(WINDOWS / "compositor" / "adapter.rs")
        self.assertIn("self.entry.device_costs()", adapter)
        self.assertIn("(self.entry.give_back_spare)(&mut before, &mut after)", adapter)
        process = read(WINDOWS / "renderer" / "process.rs")
        self.assertIn("adapter.give_back_spare()", process)
        self.assertIn("dsa_host_core::renderer::device_costs_line(", process)
        # The trim comes before the working set is emptied, so what it frees is not paged in
        # again by the trim itself.
        give_back = function(process, "fn give_back(adapter: &GfxstreamAdapter)")
        self.assertLess(give_back.index("adapter.give_back_spare()"),
                        give_back.index("K32EmptyWorkingSet"))


if __name__ == "__main__":
    unittest.main()
