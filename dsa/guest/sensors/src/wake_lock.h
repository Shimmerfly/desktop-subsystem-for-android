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
#include <optional>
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
    // With a deadline (on CLOCK_MONOTONIC, in nanoseconds) it returns 0 once that has
    // passed with none of them set. Returns 0 at once for a queue without a flag word.
    uint32_t wait(uint32_t bits, std::optional<int64_t> deadlineNs = std::nullopt);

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

// CLOCK_MONOTONIC now, in nanoseconds: the clock the wake lock's deadline is on.
int64_t monotonicNowNs();

// How long the HAL holds its wake lock for wake-up events the framework has not said it
// handled, counted from the last such event it wrote: ISensors' WAKE_LOCK_TIMEOUT_SECONDS
// (one second), after which the interface asks the HAL to let the lock go, so a framework
// that never answers cannot keep the system awake.
constexpr int64_t kWakeLockTimeoutNs = 1'000'000'000;

// How many wake-up events the framework has yet to handle, and until when the wake lock is
// held for them. Plain counting on a clock the caller reads, so it is tested on any machine.
class WakeUpCount {
   public:
    // `count` wake-up events went into the event queue at `nowNs` (CLOCK_MONOTONIC).
    void written(uint64_t count, int64_t nowNs) {
        if (count == 0) {
            return;
        }
        mPending += count;
        mDeadlineNs = nowNs + kWakeLockTimeoutNs;
    }

    // The framework says it handled `count`; true once none is left. It never counts more
    // than were written, so a count the HAL did not make (a flush it treats as a wake-up
    // event) cannot leave the HAL holding its wake lock for ever.
    bool handled(uint64_t count) {
        mPending = count >= mPending ? 0 : mPending - count;
        return mPending == 0;
    }

    // When the wake lock is to be let go even without the framework's answer; nothing while
    // no event waits, so the HAL then sleeps without a deadline.
    std::optional<int64_t> deadline() const {
        return mPending == 0 ? std::nullopt : std::optional<int64_t>(mDeadlineNs);
    }

    // True, and nothing counted any more, once `nowNs` is past the deadline.
    bool expire(int64_t nowNs) {
        if (mPending == 0 || nowNs < mDeadlineNs) {
            return false;
        }
        mPending = 0;
        return true;
    }

    void reset() { mPending = 0; }

    uint64_t pending() const { return mPending; }

   private:
    uint64_t mPending = 0;
    int64_t mDeadlineNs = 0;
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
