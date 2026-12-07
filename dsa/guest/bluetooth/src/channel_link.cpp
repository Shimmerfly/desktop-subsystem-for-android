// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "channel_link.h"

#include <utility>

namespace dsa::bluetooth {

ChannelLink::ChannelLink(FrameHandler onFrame, ConnectHandler onConnected)
    : mOnFrame(std::move(onFrame)), mOnConnected(std::move(onConnected)) {}

void ChannelLink::registered(std::shared_ptr<Daemon> daemon) {
    if (daemon == nullptr) {
        return;
    }
    {
        std::lock_guard<std::mutex> lock(mMutex);
        mOffered = std::move(daemon);
    }
    mWake.notify_all();
}

void ChannelLink::died() {
    // The binder is marked dead before its death recipients run, so the daemon that died is
    // the one that is no longer alive. Nothing is woken: there is nothing to do until the
    // service manager registers the daemon again.
    std::lock_guard<std::mutex> lock(mMutex);
    if (mSubscribed != nullptr && !mSubscribed->alive()) {
        mSubscribed.reset();
    }
    if (mOffered != nullptr && !mOffered->alive()) {
        mOffered.reset();
    }
}

void ChannelLink::stop() {
    {
        std::lock_guard<std::mutex> lock(mMutex);
        mStopping = true;
    }
    mWake.notify_all();
}

void ChannelLink::run() {
    std::unique_lock<std::mutex> lock(mMutex);
    while (true) {
        mWake.wait(lock, [this] { return mStopping || mOffered != nullptr; });
        if (mStopping) {
            return;
        }
        std::shared_ptr<Daemon> daemon = std::move(mOffered);
        mOffered.reset();
        if (mSubscribed != nullptr && mSubscribed->identity() == daemon->identity()) {
            continue;
        }
        lock.unlock();
        // Its death is asked about first, so a daemon that dies while the HAL subscribes is
        // heard of. One that refused or died is tried again when it is registered again.
        const bool subscribed = daemon->linkToDeath() && daemon->subscribe(mOnFrame);
        lock.lock();
        if (!subscribed || !daemon->alive()) {
            continue;
        }
        mSubscribed = std::move(daemon);
        lock.unlock();
        mOnConnected();
        lock.lock();
    }
}

ChannelLink::Sent ChannelLink::send(const std::vector<uint8_t>& frame) {
    std::shared_ptr<Daemon> daemon;
    {
        std::lock_guard<std::mutex> lock(mMutex);
        daemon = mSubscribed;
    }
    if (daemon == nullptr) {
        return Sent::kNoDaemon;
    }
    return daemon->send(frame) ? Sent::kTaken : Sent::kRefused;
}

}  // namespace dsa::bluetooth
