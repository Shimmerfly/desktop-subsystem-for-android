// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// dsa-power: the guest's power, health and thermal HALs. The framework's power modes and boosts
// go to the host, which runs the guest's processors to match, and the guest's battery is the host
// computer's, as the host reports it. The three are one program because each process costs the
// host memory of its own for as long as Android runs, and none of them handles anything of an
// app's.

#include <android/binder_manager.h>
#include <android/binder_process.h>

#include <csignal>
#include <memory>
#include <string>

#include "channel_client.h"
#include "health_service.h"
#include "log.h"
#include "power_messages.h"
#include "power_service.h"
#include "thermal_service.h"

using dsa::guest::ChannelClient;
using dsa::health::Health;
using dsa::power::Power;
using dsa::thermal::Thermal;

namespace {

template <typename Service>
bool serve(const std::shared_ptr<Service>& service, const char* what) {
    const std::string instance = std::string(Service::descriptor) + "/default";
    const binder_status_t status = AServiceManager_addService(service->asBinder().get(), instance.c_str());
    if (status != STATUS_OK) {
        POWER_LOGE("cannot register %s with the service manager (status %d)", instance.c_str(), status);
        return false;
    }
    POWER_LOGI("serving %s; %s", instance.c_str(), what);
    return true;
}

}  // namespace

int main() {
    signal(SIGPIPE, SIG_IGN);

    auto health = ndk::SharedRefBase::make<Health>();
    auto thermal = ndk::SharedRefBase::make<Thermal>();
    std::shared_ptr<Power> power;
    ChannelClient channel(
        [health](const std::vector<uint8_t>& frame) {
            if (const auto host = dsa::power::decodeHostPower(frame.data(), frame.size())) {
                health->hostPower(*host);
            }
        },
        [&power] {
            if (power) {
                power->channelConnected();
            }
        });
    power = ndk::SharedRefBase::make<Power>(
        [&channel](const std::vector<uint8_t>& frame) { return channel.send(frame); });

    ABinderProcess_setThreadPoolMaxThreadCount(2);
    ABinderProcess_startThreadPool();

    if (!serve(health, "the battery is the host's") || !serve(thermal, "the host keeps itself cool") ||
        !serve(power, "the host runs the guest's processors as its modes and boosts ask")) {
        return 1;
    }

    channel.start();
    ABinderProcess_joinThreadPool();
    return 1;
}
