// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// Which grants of the graphics memory shared with the guest need no flush or invalidate.
//
// The guest maps a grant of the shared graphics memory itself, and the renderer imports the
// same pages into a host memory type. When that host type is HOST_COHERENT, the host's
// vkFlushMappedMemoryRanges and vkInvalidateMappedMemoryRanges on it do nothing: the GPU sees
// what a CPU wrote, and a CPU sees what the GPU wrote, without them. The guest still reports
// such memory as the host reports its type to apps (the renderer takes HOST_COHERENT off every
// type it shows the guest), so an app that maps it flushes after it writes and invalidates
// before it reads, as Vulkan asks of non-coherent memory. Each of those calls went to the host
// and waited for its answer: a round trip for nothing.
//
// The guest asks, when it learns where its grant is, whether the host type is coherent: it
// puts kGraphicsGrantAsksCoherence where the host writes the grant's offset. A renderer that
// knows the question answers with the offset and kGraphicsGrantCoherent set in a bit no offset
// has (a grant starts on a 64 KiB granule). A renderer that does not know it answers the
// offset alone, and a guest that does not ask gets the offset alone: in either case the guest
// keeps sending the calls, as before.
//
// The guest then drops the ranges of coherent grants from an app's flush and invalidate, and
// sends nothing when none is left. Ranges of other memory (the copy path, a non-coherent host
// type) still go, so what Vulkan promises the app holds either way.

#pragma once

#include <cstddef>
#include <cstdint>
#include <mutex>
#include <unordered_set>
#include <vector>

namespace dsa {

// What the guest puts in the grant's offset before it asks: "and is the host type coherent?"
inline constexpr uint64_t kGraphicsGrantAsksCoherence = 0x4453414743484552ULL;  // "DSAGCHER"
// Set in the answered offset when the host type is coherent.
inline constexpr uint64_t kGraphicsGrantCoherent = 1;
// The bits of an answer that are not the offset: a grant starts on a 64 KiB granule.
inline constexpr uint64_t kGraphicsGrantAnswerBits = 64 * 1024 - 1;

// The renderer's answer: the grant's offset, marked coherent only when the guest asked.
inline uint64_t answerGrantOffset(uint64_t offset, uint64_t asked, bool hostCoherent) {
    if (asked == kGraphicsGrantAsksCoherence && hostCoherent) {
        return offset | kGraphicsGrantCoherent;
    }
    return offset;
}

inline bool grantIsCoherent(uint64_t answered) {
    return (answered & kGraphicsGrantCoherent) != 0;
}

inline uint64_t grantOffset(uint64_t answered) {
    return answered & ~kGraphicsGrantAnswerBits;
}

// The guest's memory whose grants are coherent, by handle, for as long as the memory lives.
class CoherentGrants {
public:
    void add(const void* memory) {
        std::lock_guard<std::mutex> lock(mutex_);
        memory_.insert(memory);
    }
    void remove(const void* memory) {
        std::lock_guard<std::mutex> lock(mutex_);
        memory_.erase(memory);
    }
    bool contains(const void* memory) const {
        std::lock_guard<std::mutex> lock(mutex_);
        return memory_.count(memory) != 0;
    }

    // The ranges of `ranges` (each with a `memory` member) whose memory is not a coherent
    // grant go into `needed`. Returns false, and leaves `needed` alone, when every range is
    // needed: the caller sends the ranges as they are.
    template <typename Range>
    bool dropCoherent(uint32_t count, const Range* ranges, std::vector<Range>* needed) const {
        std::lock_guard<std::mutex> lock(mutex_);
        if (memory_.empty() || count == 0 || !ranges) return false;
        uint32_t coherent = 0;
        for (uint32_t i = 0; i < count; ++i) {
            if (memory_.count(static_cast<const void*>(ranges[i].memory))) ++coherent;
        }
        if (coherent == 0) return false;
        needed->clear();
        needed->reserve(count - coherent);
        for (uint32_t i = 0; i < count; ++i) {
            if (!memory_.count(static_cast<const void*>(ranges[i].memory))) {
                needed->push_back(ranges[i]);
            }
        }
        return true;
    }

private:
    mutable std::mutex mutex_;
    std::unordered_set<const void*> memory_;
};

inline CoherentGrants& coherentGrants() {
    static CoherentGrants grants;
    return grants;
}

}  // namespace dsa
