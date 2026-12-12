// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// A guest HAL's end of the guest control channel: dsa-channeld's binder service. The HAL
// subscribes for the host's messages and sends its own. The daemon can start after it and can
// restart, so the client asks the service manager to tell it each time the daemon's service is
// registered, and subscribes again then (channel_link.h).
//
// The composer, Bluetooth, GNSS, power and health HALs build this one file, each with its own
// LOG_TAG.

#pragma once

#include <android/binder_auto_utils.h>
#include <android/binder_manager.h>

#include <cstdint>
#include <string>
#include <thread>
#include <vector>

#include "channel_link.h"

namespace dsa::guest {

class ChannelClient {
   public:
    using FrameHandler = ChannelLink::FrameHandler;
    using ConnectHandler = ChannelLink::ConnectHandler;

    // `onFrame` gets every frame the daemon forwards; `onConnected` runs after each
    // successful subscription.
    ChannelClient(FrameHandler onFrame, ConnectHandler onConnected);
    ~ChannelClient();

    // Needs the process's binder thread pool running: the service manager's word that the
    // daemon is registered comes in on it.
    void start();
    // Sends one encoded Envelope. Returns false, with the reason logged, when the daemon is
    // not there; what it carried is sent again on the next subscription.
    bool send(const std::vector<uint8_t>& frame);

   private:
    static void onRegistered(const char* instance, AIBinder* binder, void* cookie);
    static void onBinderDied(void* cookie);

    // The service manager keeps a pointer to this name for as long as the registration lasts.
    const std::string mName;
    ChannelLink mLink;
    ndk::ScopedAIBinder_DeathRecipient mDeath;
    AServiceManager_NotificationRegistration* mRegistration = nullptr;
    std::thread mThread;
};

}  // namespace dsa::guest
