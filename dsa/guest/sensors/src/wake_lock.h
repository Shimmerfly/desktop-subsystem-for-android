// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// What a sensors HAL with wake-up sensors owes the framework. A wake-up sensor's event must
// not be lost to the system suspending before the framework has read it, so the HAL holds a
// kernel wake lock from writing such an event until the framework says it has handled it.
// The framework says so through the wake lock queue it hands over in initialize: a fast
// message queue (android.hardware.common.fmq, synchronized read-write) of 32-bit counts,
// with the "data written" bit set on its flag word, a futex, each time it writes one.
//
// libfmq is not in the NDK, so this is its reader's part, on memory the caller has mapped:
// a 64-bit read counter and a 64-bit write counter in bytes, which only grow, and a ring of
// `capacity` bytes the counts are copied into.

#pragma once

#include <atomic>
#include <cstddef>
#include <cstdint>
#include <string>
#include <utility>

namespace dsa::sensors {

class WakeLockQueue {
   public:
    WakeLockQueue(std::atomic<uint64_t>* readCounter, std::atomic<uint64_t>* writeCounter, const uint8_t* ring,
                  size_t capacity, std::atomic<uint32_t>* flagWord);

    // Takes every count the framework has written and returns their sum.
    uint64_t take();

    // Sleeps on the flag word until one of `bits` is set, clears those and returns them.
    // Returns 0 at once for a queue without a flag word.
    uint32_t wait(uint32_t bits);

    // Sets `bits` on the flag word and wakes whoever waits for them.
    void wake(uint32_t bits);

    bool canWait() const { return mFlag != nullptr; }

   private:
    std::atomic<uint64_t>* mRead;
    std::atomic<uint64_t>* mWrite;
    const uint8_t* mRing;
    size_t mCapacity;
    std::atomic<uint32_t>* mFlag;
};

// How many wake-up events the framework has yet to handle. Plain counting, so it is tested
// on any machine.
class WakeUpCount {
   public:
    // `count` wake-up events went into the event queue.
    void written(uint64_t count) { mPending += count; }

    // The framework says it handled `count`; true once none is left. It never counts more
    // than were written, so a count the HAL did not make (a flush it treats as a wake-up
    // event) cannot leave the HAL holding its wake lock for ever.
    bool handled(uint64_t count) {
        mPending = count >= mPending ? 0 : mPending - count;
        return mPending == 0;
    }

    void reset() { mPending = 0; }

    uint64_t pending() const { return mPending; }

   private:
    uint64_t mPending = 0;
};

// A kernel wake lock of the given name (/sys/power/wake_lock and wake_unlock). Released when
// destroyed.
class KernelWakeLock {
   public:
    explicit KernelWakeLock(std::string name) : mName(std::move(name)) {}
    ~KernelWakeLock() { release(); }
    KernelWakeLock(const KernelWakeLock&) = delete;
    KernelWakeLock& operator=(const KernelWakeLock&) = delete;

    void acquire();
    void release();

   private:
    bool writeTo(const char* path);

    std::string mName;
    bool mHeld = false;
    bool mWarned = false;
};

}  // namespace dsa::sensors
