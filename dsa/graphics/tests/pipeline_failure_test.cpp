// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// What the host renderer does when the GPU driver refuses a guest's pipeline
// (dsa_pipeline_failure.h), against a fake driver, run on the build machine.

#include "dsa_pipeline_failure.h"

#include <cstdint>
#include <cstdio>
#include <string>
#include <vector>

static int failures = 0;

#define EXPECT(cond)                                                                \
    do {                                                                            \
        if (!(cond)) {                                                              \
            std::fprintf(stderr, "%s:%d: expected %s\n", __FILE__, __LINE__, #cond); \
            ++failures;                                                             \
        }                                                                           \
    } while (0)

using dsa::PipelineRecovery;
namespace r = dsa::vk_result;

// A driver that answers `withCache` and `withoutCache`, and makes `made` pipelines of a call
// that fails (as a driver may for a call with several create infos).
struct FakeDriver {
    int32_t withCache = r::kSuccess;
    int32_t withoutCache = r::kSuccess;
    int calls = 0;
    int callsWithCache = 0;
    int live = 0;
    int made = 0;

    int32_t create(bool cache) {
        ++calls;
        if (cache) ++callsWithCache;
        const int32_t result = cache ? withCache : withoutCache;
        live += dsa::pipelineFailed(result) ? made : 1;
        return result;
    }
    void dropPartial() { live = 0; }

    dsa::PipelineOutcome run(bool cacheGiven, bool cacheRefusedBefore) {
        return dsa::createPipelines(
            cacheGiven, cacheRefusedBefore, [&](bool cache) { return create(cache); },
            [&] { dropPartial(); });
    }
};

static void pr3_a_pipeline_the_driver_makes_goes_back_untouched() {
    FakeDriver driver;
    const auto outcome = driver.run(/*cacheGiven=*/true, false);
    EXPECT(outcome.result == r::kSuccess);
    EXPECT(outcome.recovery == PipelineRecovery::FirstTry);
    EXPECT(driver.calls == 1);
    EXPECT(driver.callsWithCache == 1);

    // A deferred compile is a success too: nothing is tried again.
    FakeDriver deferred;
    deferred.withCache = r::kPipelineCompileRequired;
    const auto later = deferred.run(true, false);
    EXPECT(later.result == r::kPipelineCompileRequired);
    EXPECT(later.recovery == PipelineRecovery::FirstTry);
    EXPECT(deferred.calls == 1);
}

static void pr3_a_pipeline_refused_with_the_apps_cache_is_made_without_it() {
    // The state the pipeline needs is a cache the driver takes: without the refused one, the
    // same create infos make the pipeline.
    FakeDriver driver;
    driver.withCache = r::kInitializationFailed;
    const auto outcome = driver.run(true, false);
    EXPECT(outcome.result == r::kSuccess);
    EXPECT(outcome.recovery == PipelineRecovery::WithoutCache);
    EXPECT(outcome.driverResult == r::kInitializationFailed);
    EXPECT(driver.calls == 2);
    EXPECT(driver.callsWithCache == 1);
    EXPECT(driver.live == 1);
}

static void pr3_a_refused_cache_is_left_out_of_later_pipelines() {
    FakeDriver driver;
    driver.withCache = r::kInitializationFailed;
    const auto outcome = driver.run(true, /*cacheRefusedBefore=*/true);
    EXPECT(outcome.result == r::kSuccess);
    EXPECT(outcome.recovery == PipelineRecovery::FirstTry);
    EXPECT(driver.callsWithCache == 0);
    EXPECT(driver.calls == 1);
}

static void pr3_a_failed_try_leaves_no_pipeline_behind() {
    // Two of three create infos made pipelines before the third failed: they are destroyed
    // before the try without the cache, which makes all three again.
    FakeDriver driver;
    driver.withCache = r::kInitializationFailed;
    driver.made = 2;
    driver.run(true, false);
    EXPECT(driver.live == 1);

    FakeDriver lost;
    lost.withCache = r::kInitializationFailed;
    lost.withoutCache = r::kInitializationFailed;
    lost.made = 2;
    lost.run(true, false);
    EXPECT(lost.live == 0);
}

static void nfr5_a_refusal_that_is_not_a_lost_device_is_never_reported_as_one() {
    // The driver refuses for its own reasons: the app keeps its device, and gets the driver's
    // result, with and without its cache, so the refusal stays visible.
    for (const int32_t refusal :
         {r::kInitializationFailed, r::kOutOfHostMemory, r::kOutOfDeviceMemory}) {
        FakeDriver driver;
        driver.withCache = refusal;
        driver.withoutCache = refusal;
        const auto outcome = driver.run(true, false);
        EXPECT(outcome.result == refusal);
        EXPECT(outcome.recovery == PipelineRecovery::Refused);
        EXPECT(outcome.driverResult == refusal);
        EXPECT(driver.calls == 2);
    }

    FakeDriver noCache;
    noCache.withoutCache = r::kInitializationFailed;
    const auto outcome = noCache.run(/*cacheGiven=*/false, false);
    EXPECT(outcome.result == r::kInitializationFailed);
    EXPECT(outcome.recovery == PipelineRecovery::Refused);
    EXPECT(noCache.calls == 1);
    EXPECT(!outcome.triedWithCache);
}

static void nfr5_a_lost_device_goes_to_the_app_as_lost_without_another_try() {
    // A device the driver lost answers every call with VK_ERROR_DEVICE_LOST: the app sees it
    // at once, and nothing is tried again on it.
    FakeDriver driver;
    driver.withCache = r::kDeviceLost;
    driver.made = 1;
    const auto outcome = driver.run(true, false);
    EXPECT(outcome.result == r::kDeviceLost);
    EXPECT(outcome.recovery == PipelineRecovery::DeviceLost);
    EXPECT(driver.calls == 1);
    EXPECT(driver.live == 0);

    // Lost on the try without the cache: the same.
    FakeDriver later;
    later.withCache = r::kInitializationFailed;
    later.withoutCache = r::kDeviceLost;
    const auto second = later.run(true, false);
    EXPECT(second.result == r::kDeviceLost);
    EXPECT(second.recovery == PipelineRecovery::DeviceLost);
    EXPECT(second.driverResult == r::kInitializationFailed);
}

static void nfr5_a_refused_shader_goes_back_to_the_app_as_it_is() {
    FakeDriver driver;
    driver.withoutCache = r::kInvalidShaderNv;
    const auto outcome = driver.run(false, false);
    EXPECT(outcome.result == r::kInvalidShaderNv);
    EXPECT(outcome.recovery == PipelineRecovery::Refused);
}

static void nfr5_a_refused_pipeline_is_logged_once_per_process() {
    dsa::PipelineFailureLog log;
    // Firefox's GPU process asks for the refused pipeline every frame: one line.
    int lines = 0;
    for (int frame = 0; frame < 600; ++frame) {
        if (log.first(11610)) ++lines;
    }
    EXPECT(lines == 1);
    // Another process gets its own line.
    EXPECT(log.first(528));
    EXPECT(!log.first(528));
    EXPECT(log.size() == 2);
    // A process that ended is forgotten: what it held goes, and a later process with the
    // same number logs again.
    log.forget(11610);
    EXPECT(log.size() == 1);
    EXPECT(log.first(11610));
}

static void nfr5_the_log_line_says_what_the_renderer_did() {
    dsa::PipelineOutcome outcome;
    outcome.recovery = PipelineRecovery::WithoutCache;
    EXPECT(dsa::pipelineRecoveryText(outcome).find("without") != std::string::npos);
    outcome.recovery = PipelineRecovery::DeviceLost;
    outcome.triedWithCache = true;
    EXPECT(dsa::pipelineRecoveryText(outcome).find("lost the app's Vulkan device") !=
           std::string::npos);
    outcome.recovery = PipelineRecovery::Refused;
    EXPECT(!dsa::pipelineRecoveryText(outcome).empty());
    outcome.recovery = PipelineRecovery::FirstTry;
    EXPECT(dsa::pipelineRecoveryText(outcome).empty());
    EXPECT(std::string(dsa::vkResultName(r::kInitializationFailed)) ==
           "VK_ERROR_INITIALIZATION_FAILED");
    EXPECT(std::string(dsa::vkResultName(12345)) == "an unlisted VkResult");
}

static void nfr5_the_log_line_gives_the_state_the_refusal_may_come_from() {
    dsa::PipelineState state;
    EXPECT(dsa::pipelineStateText(state).empty());
    state.devicePipelines = 4180;
    EXPECT(dsa::pipelineStateText(state) == "; the device holds 4180 pipelines");
    state.heapUsageBytes = uint64_t(17) << 30;
    state.heapBudgetBytes = uint64_t(16) << 30;
    state.heapSizeBytes = (uint64_t(18) << 30) - (uint64_t(40) << 20);
    EXPECT(dsa::pipelineStateText(state) ==
           "; the device holds 4180 pipelines; the driver counts 17408 MiB of the 18392 MiB "
           "heap for this process, against a budget of 16384 MiB");
    state.devicePipelines = -1;
    EXPECT(dsa::pipelineStateText(state).find("pipelines") == std::string::npos);
}

int main() {
    pr3_a_pipeline_the_driver_makes_goes_back_untouched();
    pr3_a_pipeline_refused_with_the_apps_cache_is_made_without_it();
    pr3_a_refused_cache_is_left_out_of_later_pipelines();
    pr3_a_failed_try_leaves_no_pipeline_behind();
    nfr5_a_refusal_that_is_not_a_lost_device_is_never_reported_as_one();
    nfr5_a_lost_device_goes_to_the_app_as_lost_without_another_try();
    nfr5_a_refused_shader_goes_back_to_the_app_as_it_is();
    nfr5_a_refused_pipeline_is_logged_once_per_process();
    nfr5_the_log_line_says_what_the_renderer_did();
    nfr5_the_log_line_gives_the_state_the_refusal_may_come_from();
    if (failures) {
        std::fprintf(stderr, "pipeline_failure_test: %d failure(s)\n", failures);
        return 1;
    }
    std::printf("pipeline_failure_test: all passed\n");
    return 0;
}
