// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// When a guest HAL (composer, Bluetooth, GNSS, power, health) subscribes to dsa-channeld,
// without binder, so the build machine tests it. Two events move it and nothing else does: the service manager
// saying the daemon's service is registered (at once if it already is, and again each time init
// starts the daemon), and the daemon's death. It never wakes on a timer to look for the daemon,
// and it never looks the daemon up: the registration hands it over.

#pragma once

#include <condition_variable>
#include <cstdint>
#include <functional>
#include <memory>
#include <mutex>
#include <vector>

namespace dsa::guest {

class ChannelLink {
   public:
    using FrameHandler = std::function<void(const std::vector<uint8_t>&)>;
    using ConnectHandler = std::function<void()>;

    // One registration of the daemon's service, as the service manager handed it over.
    class Daemon {
       public:
        virtual ~Daemon() = default;
        // False once the daemon has died.
        virtual bool alive() const = 0;
        // The same for each registration of one daemon: the service manager may hand it over
        // twice (once when the HAL asks to hear of it, once more as it registers).
        virtual const void* identity() const = 0;
        // Asks to hear of this daemon's death through the link's died(). False when it is dead
        // already.
        virtual bool linkToDeath() = 0;
        // Subscribes `onFrame` to the daemon's frames for the HAL. False, with the reason
        // logged, when the daemon refused or died meanwhile.
        virtual bool subscribe(const FrameHandler& onFrame) = 0;
        // Sends one encoded Envelope. False, with the reason logged, when it was not taken.
        virtual bool send(const std::vector<uint8_t>& frame) = 0;
    };

    enum class Sent { kTaken, kNoDaemon, kRefused };

    // `onFrame` gets every frame the daemon forwards; `onConnected` runs, on run()'s thread,
    // after each subscription, so the HAL tells each daemon what it needs to know.
    ChannelLink(FrameHandler onFrame, ConnectHandler onConnected);

    // The service manager says the daemon's service is registered. Any thread; it does no
    // binder call, as the service manager's callback must not.
    void registered(std::shared_ptr<Daemon> daemon);
    // A daemon this link asked about died. Any thread. Only the one it is subscribed to
    // matters: a daemon init has already started again does not wait for the old one's death.
    void died();

    // Subscribes to each daemon registered, until stop(). Between registrations it sleeps:
    // a daemon that died or refused is tried again only when it is registered again.
    void run();
    void stop();

    Sent send(const std::vector<uint8_t>& frame);

   private:
    FrameHandler mOnFrame;
    ConnectHandler mOnConnected;

    std::mutex mMutex;
    std::condition_variable mWake;
    // The newest registration not tried yet.
    std::shared_ptr<Daemon> mOffered;
    // The daemon subscribed to, while it lives.
    std::shared_ptr<Daemon> mSubscribed;
    bool mStopping = false;
};

}  // namespace dsa::guest
