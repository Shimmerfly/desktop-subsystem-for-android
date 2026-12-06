// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// What the host renderer does when the GPU driver refuses a pipeline a guest app asked for.
//
// A guest's vkCreateGraphicsPipelines and vkCreateComputePipelines reach the host driver with
// the app's create infos and the app's VkPipelineCache, and gfxstream hands the driver's result
// back unchanged and without a word in the log. On the owner's PC Firefox's GPU process got
// VK_ERROR_INITIALIZATION_FAILED for one pipeline from some minutes into a session on, at every
// try and for as long as the process lived, while the window showed the page without its video
// and stopped updating. ANGLE turns that result into GL_INVALID_OPERATION and nothing more: the
// draw is dropped, the context stays as it was, and the next frame asks for the same pipeline
// and gets the same refusal. Only VK_ERROR_DEVICE_LOST makes ANGLE report a context reset,
// which is what WebRender, HWUI and SurfaceFlinger's RenderEngine look for to build their GPU
// state again.
//
// So a refused pipeline goes through these steps, each run once for the call that failed:
//
//  1. Made with the app's pipeline cache, unless that cache made the driver refuse before.
//  2. Refused with a cache: made once more without it. The cache is the one thing every
//     pipeline the process makes shares, grows for the whole session and comes back from the
//     app's blob cache in the next one, so a cache the driver no longer takes makes every later
//     pipeline fail. If the driver makes the pipeline without it, the cache is left out of
//     every later pipeline of that device (the app still reads and fills it; the driver keeps
//     its own cache on disk).
//  3. Still refused with a result that speaks of the device's state rather than the app's
//     shader (initialization failed, out of host or device memory): the app's device is
//     reported lost. The call returns VK_ERROR_DEVICE_LOST, and so do the device's queue and
//     fence calls from then on, so the app drops the device and makes a new one, and the
//     driver state the old device built up goes with it.
//  4. Anything else is the app's to see, as the driver gave it.
//
// The renderer's own device (its compositor, its texture decoders) is never reported lost from
// here: it has its own recovery, and its callers handle a refusal.
//
// A refusal is written to the log once per guest process, with the call, the driver's result
// and what the renderer did. A refusal that repeats every frame would otherwise write a line
// every frame.

#pragma once

#include <cstdint>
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

// Whether a refusal speaks of the device's state rather than of what the app asked for, so the
// same call keeps failing on that device and a new device is the way out.
inline bool refusalIsDeviceState(int32_t result) {
    return result == vk_result::kInitializationFailed ||
           result == vk_result::kOutOfHostMemory || result == vk_result::kOutOfDeviceMemory;
}

// What the renderer did about a call.
enum class PipelineRecovery {
    // Made at the first try: nothing to say.
    None,
    // Refused with the app's pipeline cache, made without it; that cache is left out from now on.
    WithoutCache,
    // Refused, with and without the cache, for the device's state: the device is reported lost.
    DeviceLost,
    // Refused, and the driver's result goes back to the app.
    Refused,
};

struct PipelineOutcome {
    // What the app gets.
    int32_t result = vk_result::kSuccess;
    PipelineRecovery recovery = PipelineRecovery::None;
    // What the driver answered first, for the log.
    int32_t driverResult = vk_result::kSuccess;
    // Whether the app's pipeline cache went to the driver at the first try.
    bool triedWithCache = false;
};

// Runs the steps above. `create(withCache)` calls the driver and returns its result;
// `dropPartial()` destroys whatever pipelines a failed try still made (a call with several
// create infos may make some of them) and clears their handles, so a try after it starts clean
// and nothing it made is left behind. `cacheGiven` is whether the app named a pipeline cache,
// `cacheRefusedBefore` whether that cache made the driver refuse before, and `guestDevice`
// whether the device is a guest app's (only those are reported lost).
template <typename Create, typename DropPartial>
PipelineOutcome createPipelines(bool cacheGiven, bool cacheRefusedBefore, bool guestDevice,
                                Create&& create, DropPartial&& dropPartial) {
    PipelineOutcome outcome;
    outcome.triedWithCache = cacheGiven && !cacheRefusedBefore;
    int32_t result = create(outcome.triedWithCache);
    outcome.driverResult = result;
    if (!pipelineFailed(result)) {
        outcome.result = result;
        return outcome;
    }
    if (outcome.triedWithCache) {
        dropPartial();
        result = create(false);
        if (!pipelineFailed(result)) {
            outcome.result = result;
            outcome.recovery = PipelineRecovery::WithoutCache;
            return outcome;
        }
    }
    if (guestDevice && refusalIsDeviceState(result)) {
        dropPartial();
        outcome.result = vk_result::kDeviceLost;
        outcome.recovery = PipelineRecovery::DeviceLost;
        return outcome;
    }
    outcome.result = result;
    outcome.recovery = PipelineRecovery::Refused;
    return outcome;
}

// What the log says the renderer did, after "<call> failed for <process> with <result>: ".
inline std::string pipelineRecoveryText(const PipelineOutcome& outcome) {
    switch (outcome.recovery) {
        case PipelineRecovery::None:
            return "";
        case PipelineRecovery::WithoutCache:
            return "the driver refused it with the app's pipeline cache and made it without; "
                   "that cache is left out of this device's pipelines from now on";
        case PipelineRecovery::DeviceLost:
            return std::string(outcome.triedWithCache
                                   ? "the driver refused it with and without the app's "
                                     "pipeline cache (the second time with "
                                   : "the driver refused it, with no pipeline cache to leave "
                                     "out (") +
                   "a result that speaks of the device's state); the app's Vulkan device is "
                   "reported lost, so the app makes a new one and its drawing comes back";
        case PipelineRecovery::Refused:
            return outcome.triedWithCache
                       ? "the driver refused it with and without the app's pipeline cache; the "
                         "result goes back to the app"
                       : "the driver refused it; the result goes back to the app";
    }
    return "";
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
