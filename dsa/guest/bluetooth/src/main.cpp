// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// dsa-bluetooth: the guest's Bluetooth HAL. A virtual controller that lends the host's
// Bluetooth to Android's stack: the host does what the stack asks of the radio.
//
// It is a lazy service. servicemanager starts it when Android's Bluetooth stack asks for the
// HAL, which is when the adapter turns on, and it exits once the stack lets it go, so nothing
// of Bluetooth runs in the guest while no app uses it.

#include <android/binder_manager.h>
#include <android/binder_process.h>

#include <csignal>
#include <memory>
#include <string>

#include "channel_client.h"
#include "hci_service.h"
#include "log.h"

using namespace dsa::bluetooth;
using dsa::guest::ChannelClient;

int main() {
    signal(SIGPIPE, SIG_IGN);

    std::shared_ptr<BluetoothHci> hci;
    ChannelClient channel(
        [&hci](const std::vector<uint8_t>& frame) {
            if (hci) {
                hci->hostFrame(frame);
            }
        },
        [&hci] {
            if (hci) {
                hci->channelConnected();
            }
        });
    hci = ndk::SharedRefBase::make<BluetoothHci>(
        [&channel](const std::vector<uint8_t>& frame) { return channel.send(frame); });

    ABinderProcess_setThreadPoolMaxThreadCount(4);
    ABinderProcess_startThreadPool();

    const std::string instance = std::string(BluetoothHci::descriptor) + "/default";
    const binder_status_t status = AServiceManager_registerLazyService(hci->asBinder().get(), instance.c_str());
    if (status != STATUS_OK) {
        BT_LOGE("cannot register %s with the service manager (status %d)", instance.c_str(), status);
        return 1;
    }
    BT_LOGI("serving %s; the host's Bluetooth does what the stack asks", instance.c_str());

    channel.start();
    ABinderProcess_joinThreadPool();
    return 1;
}
