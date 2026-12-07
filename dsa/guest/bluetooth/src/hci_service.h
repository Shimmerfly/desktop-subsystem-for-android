// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// android.hardware.bluetooth.IBluetoothHci, served by the virtual controller. The stack's
// commands and ACL data go to the controller; what the controller sends goes back to the stack
// through its callbacks, or to the host through dsa-channeld, in the order it was made.

#pragma once

#include <condition_variable>
#include <cstdint>
#include <functional>
#include <memory>
#include <mutex>
#include <thread>
#include <vector>

#include <aidl/android/hardware/bluetooth/BnBluetoothHci.h>

#include "controller.h"

namespace dsa::bluetooth {

namespace hal = ::aidl::android::hardware::bluetooth;

class BluetoothHci : public hal::BnBluetoothHci {
   public:
    // `sendToHost` carries one control frame to the host; false when the daemon is not there.
    explicit BluetoothHci(std::function<bool(const std::vector<uint8_t>&)> sendToHost);
    ~BluetoothHci() override;

    ndk::ScopedAStatus initialize(const std::shared_ptr<hal::IBluetoothHciCallbacks>& callbacks) override;
    ndk::ScopedAStatus close() override;
    ndk::ScopedAStatus sendHciCommand(const std::vector<uint8_t>& command) override;
    ndk::ScopedAStatus sendAclData(const std::vector<uint8_t>& data) override;
    ndk::ScopedAStatus sendScoData(const std::vector<uint8_t>& data) override;
    ndk::ScopedAStatus sendIsoData(const std::vector<uint8_t>& data) override;

    // A control frame from the host.
    void hostFrame(const std::vector<uint8_t>& frame);
    // dsa-channeld came (back): it hears again what the stack holds, nothing included.
    void channelConnected();

   private:
    void deliver();
    void run();
    // Wakes the timekeeping thread; called with the controller locked.
    void moved();
    void stop();
    static void onStackDied(void* cookie);

    std::function<bool(const std::vector<uint8_t>&)> mSendToHost;
    // The controller and the stack's callbacks.
    std::mutex mMutex;
    Controller mController{Controller::kCentralBondFile};
    std::shared_ptr<hal::IBluetoothHciCallbacks> mCallbacks;
    bool mOpen = false;
    bool mInitialized = false;
    // Held while what the controller made goes out, so it goes out in order.
    std::mutex mDeliver;
    // The thread that tells the stack the controller is ready, and keeps time.
    std::thread mTicker;
    std::condition_variable mWake;
    bool mMoved = false;
    ndk::ScopedAIBinder_DeathRecipient mDeath;
};

}  // namespace dsa::bluetooth
