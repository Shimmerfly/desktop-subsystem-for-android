"""Tests for what the host renderer does when the GPU driver refuses a guest's pipeline.

On the owner's PC (1.1.1-dev.76, Android 17 x86_64, Firefox 161.0.1) Firefox's GPU process got
VK_ERROR_INITIALIZATION_FAILED from vkCreateGraphicsPipelines once every 20 s, while the window
showed the page without its video and stopped updating. The renderer handed the driver's result
back without a log line.

The rule itself (dsa_pipeline_failure.h) is tested in C++ against a fake driver
(tests/pipeline_failure_test.cpp). These check that the renderer's wrapper of every device's
table uses it: the pipeline is made again without the app's cache, a refused cache is left out
afterwards and forgotten with its handle, no device is reported lost that the driver did not
lose, the dispatch tables guest threads read are written only before the device reaches the
guest, and each guest process gets one log line with the device's pipelines and the driver's
memory budget."""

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

    def test_nfr5_no_device_is_reported_lost_that_the_driver_did_not_lose(self):
        # The only lost device the rule reports is the driver's own answer.
        self.assertIn("result == vk_result::kDeviceLost ? PipelineRecovery::DeviceLost", self.rule)
        self.assertNotIn("outcome.result = vk_result::kDeviceLost;", self.rule)
        self.assertNotIn("refusalIsDeviceState", self.rule)
        self.assertNotIn("guestDevice", self.rule)

    def test_nfr5_guest_threads_read_dispatch_tables_no_thread_rewrites(self):
        # A table a guest's threads call through is written only in wrap_device_table, which
        # gfxstream runs before it hands the device to the guest. Rewriting an entry later,
        # while another thread calls through it, is a data race (a plain pointer written and
        # read at once), so nothing in the wrapper does it.
        self.assertNotIn("makeDispatchLoseDevice", self.memory)
        wrap = function(self.memory, "void wrap_device_table(VkDevice device, VulkanDispatch* dispatch)")
        outside = self.memory.replace(wrap, "")
        for line in outside.splitlines():
            stripped = line.strip()
            if stripped.startswith(("/*", "*", "//")):
                continue
            self.assertNotRegex(stripped, r"dispatch->vk\w+\s*=[^=]", line)
            self.assertNotRegex(stripped, r"table->vk(?!DestroyDevice)\w+\s*=[^=]", line)

    def test_nfr5_the_log_line_gives_the_devices_pipelines_and_the_drivers_budget(self):
        log = function(self.memory, "void log_pipeline_failure(")
        self.assertIn("state.devicePipelines = held != s_device_pipelines.end() ? held->second : -1;", log)
        self.assertIn("driver_heap_state(&state);", log)
        self.assertIn("dsa::pipelineStateText(state).c_str()", log)
        # The driver is asked for its budget outside the lock, and only for this line.
        self.assertLess(log.index("}\n    /* Asked once"), log.index("driver_heap_state(&state);"))
        heap = function(self.memory, "void driver_heap_state(dsa::PipelineState* state)")
        self.assertIn("VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT", heap)
        self.assertIn("if (!s_memory_budget || !emu) {", heap)
        self.assertIn("s_memory_budget = reports_memory_budget(", self.memory)
        self.assertIn("VK_EXT_MEMORY_BUDGET_EXTENSION_NAME", function(self.memory, "bool reports_memory_budget("))

    def test_nfr5_a_devices_pipelines_are_counted_until_destroyed(self):
        create = function(self.memory, "VkResult create_pipelines(")
        self.assertIn("count_device_pipelines_locked(device, count, pipelines);", create)
        destroy = function(self.memory, "VKAPI_ATTR void VKAPI_CALL counted_destroy_pipeline(")
        self.assertIn("held->second--;", destroy)
        self.assertIn("entries.destroy_pipeline(device, pipeline, callbacks);", destroy)
        wrap = function(self.memory, "void wrap_device_table(VkDevice device, VulkanDispatch* dispatch)")
        self.assertIn("dispatch->vkDestroyPipeline = counted_destroy_pipeline;", wrap)
        forget = function(self.memory, "void forget_device(VkDevice device)")
        self.assertIn("s_device_pipelines.erase(device);", forget)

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
        self.assertLess(create.index("if (outcome.recovery == dsa::PipelineRecovery::FirstTry) {"),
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
