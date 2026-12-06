// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// When the renderer's trim thread looks.
//
// The trim gives back what the guest has let go of: the ColorBuffers it closed, once their close
// delay has passed; the Vulkan objects of destroyed resources, once the GPU has finished with
// them; the staging buffer, once no copy used it for a while; the graphics memory the guest let
// go of; and what a guest's device left behind. It used to look once a second for as long as
// the renderer ran, so a dozing Android with nothing new on its screen still woke the renderer
// every second.
//
// Everything it gives back comes from something that happened: a command on a guest's graphics
// stream, a guest process that ended, a window the renderer stopped drawing to. Whoever sees one
// says so (work()), and the thread sleeps with no time limit until then. After a look it looks
// again a second later only while that look left something waiting for its time, or more work
// came while it looked. When nothing waits, it sleeps until the next work, and work that wakes
// it within a second of its last look waits for the rest of that second, so a busy guest costs
// one look a second, as before, and an idle one none.
//
// work() runs for every read of a guest's graphics stream, so it costs one atomic store and one
// load: it takes the lock only when the thread sleeps with no time limit.

#pragma once

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <mutex>

namespace dsa {

class TrimWake {
   public:
    // How long the thread waits before it looks again while something waits for its time.
    static constexpr std::chrono::milliseconds kInterval{1000};

    // How the thread waits after a look.
    enum class Wait {
        // kInterval, then it looks again.
        Interval,
        // With no time limit, until work() or stop().
        Forever,
    };

    // After a look: `waiting` when something it saw still waits for its time (a close delay,
    // the GPU, the guest), `workCame` when work was said while it looked.
    static Wait after(bool waiting, bool workCame) {
        return waiting || workCame ? Wait::Interval : Wait::Forever;
    }

    // Something may have left the trim work. Any thread.
    void work() {
        mWork.store(true, std::memory_order_seq_cst);
        // Read after the store above: a thread that went to sleep before it sees the work.
        if (mAsleep.load(std::memory_order_seq_cst)) {
            {
                std::lock_guard<std::mutex> lock(mMutex);
            }
            mWake.notify_all();
        }
    }

    // Lets run() be called again after a stop(), before the next thread starts.
    void reset() {
        std::lock_guard<std::mutex> lock(mMutex);
        mStop = false;
    }

    // Ends run().
    void stop() {
        {
            std::lock_guard<std::mutex> lock(mMutex);
            mStop = true;
        }
        mWake.notify_all();
    }

    // Looks with `look` until stop(): `look()` gives back what it can and returns whether
    // something it saw still waits for its time. The first look waits for the first work.
    template <typename Look>
    void run(Look&& look) {
        Wait wait = Wait::Forever;
        bool looked = false;
        std::chrono::steady_clock::time_point lastLook;
        std::unique_lock<std::mutex> lock(mMutex);
        while (!mStop) {
            if (wait == Wait::Interval) {
                if (mWake.wait_for(lock, kInterval, [this] { return mStop; })) {
                    break;
                }
            } else {
                // Said before the work is read, so a work() after this read wakes the wait.
                mAsleep.store(true, std::memory_order_seq_cst);
                mWake.wait(lock, [this] {
                    return mStop || mWork.load(std::memory_order_seq_cst);
                });
                mAsleep.store(false, std::memory_order_seq_cst);
                if (mStop) {
                    break;
                }
                // Work said within a second of the last look waits for the rest of that
                // second: a guest that keeps working (work() comes with every read of its
                // stream) costs one look a second, not one look for each read.
                if (looked && mWake.wait_until(lock, lastLook + kInterval,
                                               [this] { return mStop; })) {
                    break;
                }
            }
            // The look covers the work said until now.
            mWork.store(false, std::memory_order_seq_cst);
            lastLook = std::chrono::steady_clock::now();
            looked = true;
            lock.unlock();
            const bool waiting = look();
            lock.lock();
            wait = after(waiting, mWork.load(std::memory_order_seq_cst));
            mLooks++;
        }
    }

    // How many looks run() made, for a test.
    unsigned looks() {
        std::lock_guard<std::mutex> lock(mMutex);
        return mLooks;
    }

    // Whether run() sleeps with no time limit now, for a test.
    bool asleep() const { return mAsleep.load(std::memory_order_seq_cst); }

   private:
    std::mutex mMutex;
    std::condition_variable mWake;
    std::atomic<bool> mWork{false};
    std::atomic<bool> mAsleep{false};
    bool mStop = false;
    unsigned mLooks = 0;
};

}  // namespace dsa
