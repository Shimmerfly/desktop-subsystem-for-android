// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The count of the host's device ports, read from the property dsa-channeld keeps. One thread
// per process waits in bionic's __system_property_wait for the property to change, and wakes
// the HALs that wait on it. It has no timeout: it sleeps until the property changes.

#include <sys/system_properties.h>
// The serial reads (__system_property_area_serial, __system_property_serial) are declared
// only in this header in the NDK the guest builds with; libc exports both.
#define _REALLY_INCLUDE_SYS__SYSTEM_PROPERTIES_H_
#include <sys/_system_properties.h>
#undef _REALLY_INCLUDE_SYS__SYSTEM_PROPERTIES_H_

#include <condition_variable>
#include <cstdlib>
#include <mutex>
#include <thread>

#include "port_news.h"

namespace dsa::device_ports {

namespace {

// The property's value now, as a count: 0 while it is unset.
uint32_t readCount(const prop_info* info) {
    uint32_t count = 0;
    __system_property_read_callback(
        info,
        [](void* out, const char*, const char* value, uint32_t) {
            *static_cast<uint32_t*>(out) = static_cast<uint32_t>(std::strtoul(value, nullptr, 10));
        },
        &count);
    return count;
}

class SystemPortNews final : public PortNews {
   public:
    SystemPortNews() {
        mCount = currentCount(nullptr);
        std::thread([this] { watch(); }).detach();
    }

    uint32_t count() override {
        std::lock_guard<std::mutex> lock(mLock);
        return mCount;
    }

    bool waitPast(uint32_t seen, const std::function<bool()>& stopping) override {
        std::unique_lock<std::mutex> lock(mLock);
        mChanged.wait(lock, [&] { return mCount != seen || stopping(); });
        return mCount != seen;
    }

    void wake() override {
        std::lock_guard<std::mutex> lock(mLock);
        mChanged.notify_all();
    }

   private:
    // The count now, and the serial to wait from in `serial`. While the property does not
    // exist yet, the serial is the whole area's, which its creation changes; it is taken
    // before looking for the property, so a creation in between is not missed.
    static uint32_t currentCount(uint32_t* serial, const prop_info** found = nullptr) {
        const uint32_t area = __system_property_area_serial();
        const prop_info* info = __system_property_find(kProperty);
        if (found != nullptr) {
            *found = info;
        }
        if (info == nullptr) {
            if (serial != nullptr) *serial = area;
            return 0;
        }
        if (serial != nullptr) *serial = __system_property_serial(info);
        return readCount(info);
    }

    void watch() {
        for (;;) {
            uint32_t serial = 0;
            const prop_info* info = nullptr;
            const uint32_t now = currentCount(&serial, &info);
            {
                std::lock_guard<std::mutex> lock(mLock);
                if (now != mCount) {
                    mCount = now;
                    mChanged.notify_all();
                }
            }
            uint32_t changed = 0;
            // No timeout: this returns only when the property (or, before it exists, any
            // property) changes.
            __system_property_wait(info, serial, &changed, nullptr);
        }
    }

    std::mutex mLock;
    std::condition_variable mChanged;
    uint32_t mCount = 0;
};

}  // namespace

PortNews& systemPortNews() {
    // Never destroyed: its thread waits for the life of the process.
    static PortNews* news = new SystemPortNews();
    return *news;
}

}  // namespace dsa::device_ports
