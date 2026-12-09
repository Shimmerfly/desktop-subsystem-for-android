// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "channel_client.h"

#include <android/log.h>

#include <memory>
#include <string>
#include <utility>

#include <aidl/io/github/thisisthepy/dsa/channel/BnChannelListener.h>
#include <aidl/io/github/thisisthepy/dsa/channel/IChannel.h>

// Each HAL's program logs under its own tag (dsa-hwcomposer, dsa-bluetooth, dsa-gnss, dsa-power,
// dsa-health), which its CMakeLists.txt sets.
#ifndef LOG_TAG
#error "build channel_client.cpp with the HAL's LOG_TAG defined"
#endif

#define CHANNEL_LOGE(...) __android_log_print(ANDROID_LOG_ERROR, LOG_TAG, __VA_ARGS__)
#define CHANNEL_LOGW(...) __android_log_print(ANDROID_LOG_WARN, LOG_TAG, __VA_ARGS__)
#define CHANNEL_LOGI(...) __android_log_print(ANDROID_LOG_INFO, LOG_TAG, __VA_ARGS__)

namespace dsa::guest {

namespace channel = aidl::io::github::thisisthepy::dsa::channel;

namespace {

class Listener : public channel::BnChannelListener {
   public:
    explicit Listener(ChannelClient::FrameHandler onFrame) : mOnFrame(std::move(onFrame)) {}

    ndk::ScopedAStatus onFrame(const std::vector<uint8_t>& frame) override {
        mOnFrame(frame);
        return ndk::ScopedAStatus::ok();
    }

    // The daemon calls this on the agent's listener alone; a HAL is never told a property.
    ndk::ScopedAStatus onProperty(const std::string& /*name*/,
                                  const std::string& /*value*/) override {
        return ndk::ScopedAStatus::ok();
    }

   private:
    ChannelClient::FrameHandler mOnFrame;
};

// One registration of dsa-channeld's service: the binder the service manager handed over.
class BinderDaemon : public ChannelLink::Daemon {
   public:
    BinderDaemon(ndk::SpAIBinder binder, AIBinder_DeathRecipient* death, void* cookie)
        : mBinder(std::move(binder)), mDeath(death), mCookie(cookie) {}

    bool alive() const override { return AIBinder_isAlive(mBinder.get()); }

    // The binder NDK hands out one AIBinder per remote object while it is referenced.
    const void* identity() const override { return mBinder.get(); }

    bool linkToDeath() override {
        const binder_status_t status = AIBinder_linkToDeath(mBinder.get(), mDeath, mCookie);
        if (status != STATUS_OK) {
            CHANNEL_LOGW("the control channel daemon died before the subscription (status %d)", status);
            return false;
        }
        return true;
    }

    bool subscribe(const ChannelLink::FrameHandler& onFrame) override {
        // Asks the daemon for its interface, a binder call, so it is made here on the
        // client's thread and not in the service manager's callback.
        mChannel = channel::IChannel::fromBinder(mBinder);
        if (!mChannel) {
            CHANNEL_LOGE("the registered control channel service is not an IChannel");
            return false;
        }
        const ndk::ScopedAStatus status = mChannel->subscribe(ndk::SharedRefBase::make<Listener>(onFrame));
        if (!status.isOk()) {
            CHANNEL_LOGE("the control channel daemon refused the subscription: %s; it is tried again "
                         "when the daemon is registered again",
                         status.getDescription().c_str());
            return false;
        }
        return true;
    }

    bool send(const std::vector<uint8_t>& frame) override {
        const ndk::ScopedAStatus status = mChannel->send(frame);
        if (!status.isOk()) {
            CHANNEL_LOGE("the control channel daemon refused a frame: %s", status.getDescription().c_str());
            return false;
        }
        return true;
    }

   private:
    ndk::SpAIBinder mBinder;
    AIBinder_DeathRecipient* mDeath;
    void* mCookie;
    std::shared_ptr<channel::IChannel> mChannel;
};

}  // namespace

ChannelClient::ChannelClient(FrameHandler onFrame, ConnectHandler onConnected)
    : mName(std::string(channel::IChannel::descriptor) + "/default"),
      mLink(std::move(onFrame),
            [onConnected = std::move(onConnected)] {
                CHANNEL_LOGI("subscribed to the control channel");
                onConnected();
            }),
      mDeath(AIBinder_DeathRecipient_new(&ChannelClient::onBinderDied)) {}

ChannelClient::~ChannelClient() {
    // No registration callback runs once this returns.
    if (mRegistration != nullptr) {
        AServiceManager_NotificationRegistration_delete(mRegistration);
    }
    mLink.stop();
    if (mThread.joinable()) {
        mThread.join();
    }
}

void ChannelClient::start() {
    mThread = std::thread([this] { mLink.run(); });
    // The service manager calls back now if the daemon's service is registered, and each time
    // init starts the daemon again and it registers. It answers only a process that may find
    // the service, the same check as for looking it up, so a refused process could not look
    // the daemon up either and does not try.
    mRegistration = AServiceManager_registerForServiceNotifications(mName.c_str(), &ChannelClient::onRegistered, this);
    if (mRegistration == nullptr) {
        CHANNEL_LOGE("the service manager refused to report %s; the host hears nothing from this HAL "
                     "until it starts again. If the log shows SELinux denying find on it, the image's "
                     "policy lacks the HAL's rule",
                     mName.c_str());
        return;
    }
    CHANNEL_LOGI("waiting for the service manager to report %s", mName.c_str());
}

void ChannelClient::onRegistered(const char*, AIBinder* binder, void* cookie) {
    auto* self = static_cast<ChannelClient*>(cookie);
    // The callback owns one strong reference to the binder, which the SpAIBinder takes over and
    // lets go of when the link is done with this registration.
    self->mLink.registered(std::make_shared<BinderDaemon>(ndk::SpAIBinder(binder), self->mDeath.get(), self));
}

void ChannelClient::onBinderDied(void* cookie) {
    auto* self = static_cast<ChannelClient*>(cookie);
    CHANNEL_LOGW("the control channel daemon died; waiting for the service manager to report it again");
    self->mLink.died();
}

bool ChannelClient::send(const std::vector<uint8_t>& frame) {
    switch (mLink.send(frame)) {
        case ChannelLink::Sent::kTaken:
            return true;
        case ChannelLink::Sent::kNoDaemon:
            CHANNEL_LOGW("the control channel daemon is not there; a frame of %zu bytes waits for it", frame.size());
            return false;
        case ChannelLink::Sent::kRefused:
            return false;
    }
    return false;
}

}  // namespace dsa::guest
