// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// What the host renderer does when the GPU driver refuses a pipeline a guest app asked for.
//
// A guest's vkCreateGraphicsPipelines and vkCreateComputePipelines reach the host driver with
// the app's create infos and the app's VkPipelineCache, and gfxstream hands the driver's result
// back unchanged and without a word in the log. On the owner's PC Firefox's GPU process got
// VK_ERROR_INITIALIZATION_FAILED for one pipeline once every 20 s for 20 minutes, while its
// window showed the page without its video and stopped updating, and the refusals stopped by
// themselves once the window was made smaller and moved to the other monitor. ANGLE turns that
// result into GL_INVALID_OPERATION and asks for the same pipeline at the next draw that needs
// it; it keeps no list of refused pipelines.
//
// So a refused pipeline goes through these steps, each run once for the call that failed:
//
//  1. Made with the app's pipeline cache, unless that cache made the driver refuse before.
//  2. Refused with a cache, for any reason but a lost device: made once more without it. The
//     cache is the one input every pipeline of the process shares, and it grows for the whole
//     session and comes back from the app's blob cache in the next one. If the driver makes the
//     pipeline without it, the cache is left out of every later pipeline of that device (the
//     app still reads and fills it; the driver keeps its own cache on disk).
//  3. The driver says the device is lost (VK_ERROR_DEVICE_LOST): that is the app's answer. A
//     lost device answers every later call with the same result, its queue and fence calls
//     among them, so ANGLE reports a context reset and the app makes a new device. Nothing in
//     the renderer rewrites the device's dispatch table for it: the table is filled once,
//     before the device reaches the guest, and only read after that.
//  4. Anything else is the app's to see, as the driver gave it. A refusal that is not a lost
//     device is never reported as one: the app would drop a device that still works, and the
//     refusal's cause would be hidden behind a recovery.
//
// A refusal is written to the log once per guest process, with the call, the driver's result,
// what the renderer did, and the state the refusal may come from: how many pipelines the device
// holds, and how much of the GPU memory heap the driver says this process uses against its
// budget. A refusal that repeats would otherwise write a line each time.

#pragma once

#include <cstdint>
#include <cstdio>
#include <set>
#include <string>

namespace dsa {

// VkResult values, so the rule can be tested without the Vulkan headers.
namespace vk_result {
inline constexpr int32_t kSuccess = 0;
inline constexpr int32_t kPipelineCompileRequired = 1000297000;
inline constexpr int32_t kOutOfHostMemory = -1;
inline constexpr int32_t kOutOfDeviceMemory = -2;
inline constexpr int32_t kInitializationFailed = -3;
inline constexpr int32_t kDeviceLost = -4;
inline constexpr int32_t kInvalidShaderNv = -1000012000;
}  // namespace vk_result

inline const char* vkResultName(int32_t result) {
    switch (result) {
        case vk_result::kSuccess:
            return "VK_SUCCESS";
        case vk_result::kPipelineCompileRequired:
            return "VK_PIPELINE_COMPILE_REQUIRED";
        case vk_result::kOutOfHostMemory:
            return "VK_ERROR_OUT_OF_HOST_MEMORY";
        case vk_result::kOutOfDeviceMemory:
            return "VK_ERROR_OUT_OF_DEVICE_MEMORY";
        case vk_result::kInitializationFailed:
            return "VK_ERROR_INITIALIZATION_FAILED";
        case vk_result::kDeviceLost:
            return "VK_ERROR_DEVICE_LOST";
        case vk_result::kInvalidShaderNv:
            return "VK_ERROR_INVALID_SHADER_NV";
        default:
            return "an unlisted VkResult";
    }
}

// Whether a pipeline creation failed. VK_PIPELINE_COMPILE_REQUIRED is a success code: the app
// asked not to wait for a compile.
inline bool pipelineFailed(int32_t result) { return result < 0; }

// What the renderer did about a call.
enum class PipelineRecovery {
    // Made at the first try: nothing to say.
    FirstTry,
    // Refused with the app's pipeline cache, made without it; that cache is left out from now on.
    WithoutCache,
    // The driver lost the device: the app gets VK_ERROR_DEVICE_LOST and makes a new one.
    DeviceLost,
    // Refused, and the driver's result goes back to the app.
    Refused,
};

struct PipelineOutcome {
    // What the app gets.
    int32_t result = vk_result::kSuccess;
    PipelineRecovery recovery = PipelineRecovery::FirstTry;
    // What the driver answered first, for the log.
    int32_t driverResult = vk_result::kSuccess;
    // Whether the app's pipeline cache went to the driver at the first try.
    bool triedWithCache = false;
};

// Runs the steps above. `create(withCache)` calls the driver and returns its result;
// `dropPartial()` destroys whatever pipelines a failed try still made (a call with several
// create infos may make some of them) and clears their handles, so a try after it starts clean
// and nothing it made is left behind. `cacheGiven` is whether the app named a pipeline cache,
// and `cacheRefusedBefore` whether that cache made the driver refuse before.
template <typename Create, typename DropPartial>
PipelineOutcome createPipelines(bool cacheGiven, bool cacheRefusedBefore, Create&& create,
                                DropPartial&& dropPartial) {
    PipelineOutcome outcome;
    outcome.triedWithCache = cacheGiven && !cacheRefusedBefore;
    int32_t result = create(outcome.triedWithCache);
    outcome.driverResult = result;
    if (!pipelineFailed(result)) {
        outcome.result = result;
        return outcome;
    }
    dropPartial();
    if (outcome.triedWithCache && result != vk_result::kDeviceLost) {
        result = create(false);
        if (!pipelineFailed(result)) {
            outcome.result = result;
            outcome.recovery = PipelineRecovery::WithoutCache;
            return outcome;
        }
        dropPartial();
    }
    outcome.result = result;
    outcome.recovery =
        result == vk_result::kDeviceLost ? PipelineRecovery::DeviceLost : PipelineRecovery::Refused;
    return outcome;
}

// What the log says the renderer did, after "<call> failed for <process> with <result>: ".
inline std::string pipelineRecoveryText(const PipelineOutcome& outcome) {
    switch (outcome.recovery) {
        case PipelineRecovery::FirstTry:
            return "";
        case PipelineRecovery::WithoutCache:
            return "the driver refused it with the app's pipeline cache and made it without; "
                   "that cache is left out of this device's pipelines from now on";
        case PipelineRecovery::DeviceLost:
            return "the driver lost the app's Vulkan device; the app gets VK_ERROR_DEVICE_LOST "
                   "and makes a new one";
        case PipelineRecovery::Refused:
            return outcome.triedWithCache
                       ? "the driver refused it with and without the app's pipeline cache; the "
                         "result goes back to the app"
                       : "the driver refused it; the result goes back to the app";
    }
    return "";
}

// The state a refusal may come from, as the log line gives it: what the device holds, and the
// GPU memory the driver counts for this process. A value not known is left out.
struct PipelineState {
    // The pipelines the app's device holds now (made and not destroyed); -1 for not known.
    int64_t devicePipelines = -1;
    // The driver's own numbers for the heap the device's memory is in (VK_EXT_memory_budget):
    // what this process uses of it and what it may use. 0 for not known.
    uint64_t heapUsageBytes = 0;
    uint64_t heapBudgetBytes = 0;
    uint64_t heapSizeBytes = 0;
};

// "; the device holds N pipelines; the driver counts X MiB of the Y MiB heap for this process,
// against a budget of Z MiB", or as much of it as is known.
inline std::string pipelineStateText(const PipelineState& state) {
    std::string text;
    char part[200];
    if (state.devicePipelines >= 0) {
        std::snprintf(part, sizeof(part), "; the device holds %lld pipelines",
                      static_cast<long long>(state.devicePipelines));
        text += part;
    }
    if (state.heapBudgetBytes != 0) {
        std::snprintf(part, sizeof(part),
                      "; the driver counts %llu MiB of the %llu MiB heap for this process, "
                      "against a budget of %llu MiB",
                      static_cast<unsigned long long>(state.heapUsageBytes >> 20),
                      static_cast<unsigned long long>(state.heapSizeBytes >> 20),
                      static_cast<unsigned long long>(state.heapBudgetBytes >> 20));
        text += part;
    }
    return text;
}

// The guest processes whose refusal is already in the log. Not thread safe: the caller locks.
class PipelineFailureLog {
   public:
    // True the first time a process is named, when the caller writes the line.
    bool first(uint64_t process) { return mLogged.insert(process).second; }
    // The process ended: a new one with the same number logs again.
    void forget(uint64_t process) { mLogged.erase(process); }
    size_t size() const { return mLogged.size(); }

   private:
    std::set<uint64_t> mLogged;
};

}  // namespace dsa
