"""Tests for what the host renderer does when the GPU driver refuses a guest's pipeline.

On the owner's PC (1.1.1-dev.76, Android 17 x86_64, Firefox 161.0.1) Firefox's GPU process got
VK_ERROR_INITIALIZATION_FAILED from vkCreateGraphicsPipelines for one pipeline from some minutes
into the session on, at every try, while the window showed the page without its video and
stopped updating. The renderer handed the driver's result back without a log line, and ANGLE
turns that result into GL_INVALID_OPERATION only, so WebRender asked for the same pipeline
again and again.

The rule itself (dsa_pipeline_failure.h) is tested in C++ against a fake driver
(tests/pipeline_failure_test.cpp). These check that the renderer's wrapper of every device's
table uses it: the pipeline is made again without the app's cache, a refused cache is left out
afterwards and forgotten with its handle, a guest device the driver cannot make pipelines on is
reported lost through its queue and fence calls, and each guest process gets one log line."""

import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
HOST = HERE / "host"


def read(path):
    return path.read_text(encoding="utf-8")


def function(source, signature):
    body = source[source.index(signature):]
    return body[:body.index("\n}\n")]


class PipelineFailureTests(unittest.TestCase):
    def setUp(self):
        self.memory = read(HOST / "dsa_gfx_memory.cpp")
        self.rule = read(HERE / "include" / "dsa_pipeline_failure.h")

    def test_pr3_both_pipeline_calls_go_through_the_rule(self):
        for name, entry in (("counted_graphics_pipelines(", "entries.graphics("),
                            ("counted_compute_pipelines(", "entries.compute(")):
            body = function(self.memory, "VKAPI_ATTR VkResult VKAPI_CALL " + name)
            self.assertIn("return create_pipelines(", body)
            # The driver is called with the cache the rule chose, not the app's.
            self.assertIn(entry + "device, with, count, infos, callbacks", body)
        create = function(self.memory, "VkResult create_pipelines(")
        self.assertIn("dsa::createPipelines(", create)
        self.assertIn("with_cache ? cache : VK_NULL_HANDLE", create)

    def test_pr3_a_refused_cache_is_left_out_until_the_app_destroys_it(self):
        create = function(self.memory, "VkResult create_pipelines(")
        self.assertIn("refused_before = s_refused_caches.count({device, cache}) != 0;", create)
        self.assertIn("s_refused_caches.insert({device, cache});", create)
        destroy = function(self.memory, "VKAPI_ATTR void VKAPI_CALL counted_destroy_pipeline_cache(")
        self.assertIn("s_refused_caches.erase({device, cache});", destroy)
        self.assertIn("entries.destroy_cache(device, cache, callbacks);", destroy)
        wrap = function(self.memory, "void wrap_device_table(VkDevice device, VulkanDispatch* dispatch)")
        self.assertIn("dispatch->vkDestroyPipelineCache = counted_destroy_pipeline_cache;", wrap)
        self.assertIn("entries.destroy_pipeline = dispatch->vkDestroyPipeline;", wrap)
        forget = function(self.memory, "void forget_device(VkDevice device)")
        self.assertIn("s_refused_caches.erase(it)", forget)

    def test_pr3_a_failed_try_leaves_no_pipeline_behind(self):
        create = function(self.memory, "VkResult create_pipelines(")
        self.assertIn("entries.destroy_pipeline(device, pipelines[i], callbacks);", create)
        self.assertIn("pipelines[i] = VK_NULL_HANDLE;", create)

    def test_nfr5_only_a_guest_device_is_reported_lost(self):
        create = function(self.memory, "VkResult create_pipelines(")
        self.assertIn("const bool guest_device = process != 0 && !own_device && entries.table != nullptr;", create)
        lost = create[create.index("dsa::PipelineRecovery::DeviceLost) {"):]
        self.assertIn("gfxstream::vk::makeDispatchLoseDevice(entries.table);", lost)
        self.assertIn("outcome.result = vk_result::kDeviceLost;", self.rule)

    def test_nfr5_a_refused_pipeline_is_logged_once_per_process(self):
        log = function(self.memory, "void log_pipeline_failure(")
        self.assertIn("if (!s_pipeline_failures.first(process)) {", log)
        self.assertIn("dsa_gfx_log_line('W', line);", log)
        # The line is written outside the lock.
        self.assertLess(log.index("label = process_label_locked(process);"),
                        log.index("std::snprintf("))
        forget = function(self.memory, "void dsa_gfx_memory_process_forget(")
        self.assertIn("s_pipeline_failures.forget(puid);", forget)
        create = function(self.memory, "VkResult create_pipelines(")
        # A pipeline made at the first try writes nothing.
        self.assertLess(create.index("if (outcome.recovery == dsa::PipelineRecovery::None) {"),
                        create.index("log_pipeline_failure("))

    def test_nfr5_no_silent_refusal_by_the_renderer_itself(self):
        for name in ("counted_graphics_pipelines(", "counted_compute_pipelines("):
            body = function(self.memory, "VKAPI_ATTR VkResult VKAPI_CALL " + name)
            missing = body[body.index("if (!entries."):body.index("return VK_ERROR_INITIALIZATION_FAILED;")]
            self.assertIn("log_pipeline_failure(", missing)

    def test_pr3_the_rule_runs_in_the_graphics_tests(self):
        tests = read(HERE / "tests" / "test.sh")
        self.assertIn('"$here/pipeline_failure_test.cpp" -o "$out/pipeline_failure_test"', tests)
        self.assertIn('"$out/pipeline_failure_test"', tests)


if __name__ == "__main__":
    unittest.main()
