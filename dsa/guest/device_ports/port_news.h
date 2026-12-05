// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The word that the host has started listening on one of the guest's device ports (sound,
// cameras, sensors, video decoding), for the HALs that reach those ports.
//
// A vsock port that starts listening tells nobody, so the host says it instead: its service
// tells dsa-channeld, which counts each such word in the system property
// vendor.dsa.device_ports. A HAL notes the count before it tries its port; when the try fails,
// it waits for the count to change and tries again then. Nothing here wakes on a timer, so a
// HAL whose host is away sleeps until the host is back.

#pragma once

#include <cstdint>
#include <functional>

namespace dsa::device_ports {

// The property dsa-channeld counts the host's device ports in.
constexpr const char* kProperty = "vendor.dsa.device_ports";

class PortNews {
   public:
    virtual ~PortNews() = default;

    // The count now. A HAL reads it before it tries its port, so a word that comes while it
    // tries still ends the wait after it.
    virtual uint32_t count() = 0;

    // Waits until the count differs from `seen`, or until `stopping` holds when the waiter is
    // woken by wake(). True when the count changed, false when it stopped.
    virtual bool waitPast(uint32_t seen, const std::function<bool()>& stopping) = 0;

    // Has every waiter look at its `stopping` again: called after a HAL sets what its
    // `stopping` reads.
    virtual void wake() = 0;
};

// The count dsa-channeld keeps, read from the property. One per process, made on first use.
PortNews& systemPortNews();

}  // namespace dsa::device_ports
