// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// A count of the host's device ports that a test moves by hand, for the HALs' tests, which run
// off Android where there is no property to wait on. It also counts how often a HAL looked.

#pragma once

#include <condition_variable>
#include <mutex>

#include "port_news.h"

namespace dsa::device_ports {

class FakePortNews final : public PortNews {
   public:
    uint32_t count() override {
        std::lock_guard<std::mutex> lock(mLock);
        ++mLooks;
        return mCount;
    }

    bool waitPast(uint32_t seen, const std::function<bool()>& stopping) override {
        std::unique_lock<std::mutex> lock(mLock);
        ++mWaiters;
        mChanged.notify_all();
        mChanged.wait(lock, [&] { return mCount != seen || stopping(); });
        --mWaiters;
        return mCount != seen;
    }

    void wake() override {
        std::lock_guard<std::mutex> lock(mLock);
        mChanged.notify_all();
    }

    // The host started listening on a device port.
    void portListening() {
        std::lock_guard<std::mutex> lock(mLock);
        ++mCount;
        mChanged.notify_all();
    }

    // Waits until someone waits for the count, for at most `within`. True when someone does.
    template <typename Duration>
    bool waitForWaiter(Duration within) {
        std::unique_lock<std::mutex> lock(mLock);
        return mChanged.wait_for(lock, within, [&] { return mWaiters > 0; });
    }

    // How many times a HAL read the count: once before each try of its port.
    uint32_t looks() {
        std::lock_guard<std::mutex> lock(mLock);
        return mLooks;
    }

   private:
    std::mutex mLock;
    std::condition_variable mChanged;
    uint32_t mCount = 0;
    uint32_t mLooks = 0;
    int mWaiters = 0;
};

}  // namespace dsa::device_ports
