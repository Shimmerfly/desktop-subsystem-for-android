// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "wake_lock.h"

#include <linux/futex.h>
#include <sys/syscall.h>
#include <unistd.h>

#include <climits>
#include <cstring>

namespace dsa::sensors {

WakeLockQueue::WakeLockQueue(std::atomic<uint64_t>* readCounter, std::atomic<uint64_t>* writeCounter,
                             const uint8_t* ring, size_t capacity, std::atomic<uint32_t>* flagWord)
    : mRead(readCounter), mWrite(writeCounter), mRing(ring), mCapacity(capacity), mFlag(flagWord) {}

uint64_t WakeLockQueue::take() {
    constexpr size_t kItem = sizeof(int32_t);
    if (mCapacity < kItem) {
        return 0;
    }
    uint64_t at = mRead->load(std::memory_order_relaxed);
    const uint64_t written = mWrite->load(std::memory_order_acquire);
    uint64_t sum = 0;
    while (written - at >= kItem) {
        // The ring holds whole items, so none straddles its end.
        int32_t count = 0;
        std::memcpy(&count, mRing + static_cast<size_t>(at % mCapacity), kItem);
        if (count > 0) {
            sum += static_cast<uint64_t>(count);
        }
        at += kItem;
    }
    mRead->store(at, std::memory_order_release);
    return sum;
}

uint32_t WakeLockQueue::wait(uint32_t bits) {
    if (mFlag == nullptr || bits == 0) {
        return 0;
    }
    for (;;) {
        // As libfmq's EventFlag waits: take the bits that are set; if none is, sleep until
        // the word changes from what was read, then look again.
        const uint32_t old = mFlag->fetch_and(~bits);
        if ((old & bits) != 0) {
            return old & bits;
        }
        syscall(SYS_futex, reinterpret_cast<uint32_t*>(mFlag), FUTEX_WAIT_BITSET, old & ~bits, nullptr, nullptr,
                bits);
    }
}

void WakeLockQueue::wake(uint32_t bits) {
    if (mFlag == nullptr) {
        return;
    }
    const uint32_t old = mFlag->fetch_or(bits);
    if ((~old & bits) != 0) {
        syscall(SYS_futex, reinterpret_cast<uint32_t*>(mFlag), FUTEX_WAKE_BITSET, INT_MAX, nullptr, nullptr, bits);
    }
}

}  // namespace dsa::sensors
