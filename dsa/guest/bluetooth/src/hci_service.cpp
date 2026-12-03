// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0

#include "hci_service.h"

#include <chrono>

#include "log.h"

namespace dsa::bluetooth {

namespace {

int64_t nowMs() {
    return std::chrono::duration_cast<std::chrono::milliseconds>(
               std::chrono::steady_clock::now().time_since_epoch())
        .count();
}

// How often the controller is given the time while the stack runs.
constexpr auto kTick = std::chrono::milliseconds(100);

}  // namespace

BluetoothHci::BluetoothHci(std::function<bool(const std::vector<uint8_t>&)> sendToHost)
    : mSendToHost(std::move(sendToHost)), mDeath(AIBinder_DeathRecipient_new(&BluetoothHci::onStackDied)) {}

BluetoothHci::~BluetoothHci() { stop(); }

ndk::ScopedAStatus BluetoothHci::initialize(const std::shared_ptr<hal::IBluetoothHciCallbacks>& callbacks) {
    if (!callbacks) {
        return ndk::ScopedAStatus::fromExceptionCode(EX_ILLEGAL_ARGUMENT);
    }
    {
        std::lock_guard<std::mutex> lock(mMutex);
        if (mOpen) {
            BT_LOGW("the stack initialized the controller twice");
            callbacks->initializationComplete(hal::Status::ALREADY_INITIALIZED);
            return ndk::ScopedAStatus::ok();
        }
        mOpen = true;
        mInitialized = false;
        mCallbacks = callbacks;
        mController.open(nowMs());
    }
    AIBinder_linkToDeath(callbacks->asBinder().get(), mDeath.get(), this);
    deliver();
    if (mTicker.joinable()) mTicker.join();
    mTicker = std::thread([this] { run(); });
    BT_LOGI("the stack started; the host's Bluetooth is asked for");
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus BluetoothHci::close() {
    stop();
    BT_LOGI("the stack stopped; the host lets its Bluetooth go");
    return ndk::ScopedAStatus::ok();
}

void BluetoothHci::stop() {
    std::shared_ptr<hal::IBluetoothHciCallbacks> callbacks;
    {
        std::lock_guard<std::mutex> lock(mMutex);
        if (!mOpen) return;
        mOpen = false;
        mController.close();
        callbacks = std::move(mCallbacks);
        mCallbacks.reset();
    }
    mWake.notify_all();
    deliver();
    if (callbacks) {
        AIBinder_unlinkToDeath(callbacks->asBinder().get(), mDeath.get(), this);
    }
    if (mTicker.joinable() && mTicker.get_id() != std::this_thread::get_id()) mTicker.join();
}

void BluetoothHci::onStackDied(void* cookie) {
    auto* self = static_cast<BluetoothHci*>(cookie);
    BT_LOGW("the Bluetooth stack died; its connections end");
    std::thread([self] { self->stop(); }).detach();
}

// The controller tells the stack it is ready once the host's adapter is known (or after a
// short wait without it), and then keeps time: discovery ends, unanswered requests fail.
void BluetoothHci::run() {
    std::unique_lock<std::mutex> lock(mMutex);
    while (mOpen) {
        const int64_t now = nowMs();
        if (!mInitialized && mController.ready(now)) {
            mInitialized = true;
            auto callbacks = mCallbacks;
            lock.unlock();
            if (callbacks) callbacks->initializationComplete(hal::Status::SUCCESS);
            lock.lock();
            continue;
        }
        mController.tick(now);
        lock.unlock();
        deliver();
        lock.lock();
        mWake.wait_for(lock, kTick, [this] { return !mOpen; });
    }
}

void BluetoothHci::deliver() {
    std::lock_guard<std::mutex> order(mDeliver);
    std::vector<Outgoing> out;
    std::shared_ptr<hal::IBluetoothHciCallbacks> callbacks;
    {
        std::lock_guard<std::mutex> lock(mMutex);
        out = mController.take();
        callbacks = mCallbacks;
    }
    for (const Outgoing& item : out) {
        switch (item.kind) {
            case Outgoing::Kind::Event:
                if (callbacks) callbacks->hciEventReceived(item.bytes);
                break;
            case Outgoing::Kind::Acl:
                if (callbacks) callbacks->aclDataReceived(item.bytes);
                break;
            case Outgoing::Kind::Host:
                mSendToHost(item.bytes);
                break;
        }
    }
}

ndk::ScopedAStatus BluetoothHci::sendHciCommand(const std::vector<uint8_t>& command) {
    {
        std::lock_guard<std::mutex> lock(mMutex);
        if (!mOpen) return ndk::ScopedAStatus::fromExceptionCode(EX_ILLEGAL_STATE);
        mController.command(command, nowMs());
    }
    deliver();
    return ndk::ScopedAStatus::ok();
}

ndk::ScopedAStatus BluetoothHci::sendAclData(const std::vector<uint8_t>& data) {
    {
        std::lock_guard<std::mutex> lock(mMutex);
        if (!mOpen) return ndk::ScopedAStatus::fromExceptionCode(EX_ILLEGAL_STATE);
        mController.acl(data, nowMs());
    }
    deliver();
    return ndk::ScopedAStatus::ok();
}

// No SCO or ISO: the controller says it has neither, and the host's audio stays on the host.
ndk::ScopedAStatus BluetoothHci::sendScoData(const std::vector<uint8_t>&) { return ndk::ScopedAStatus::ok(); }

ndk::ScopedAStatus BluetoothHci::sendIsoData(const std::vector<uint8_t>&) { return ndk::ScopedAStatus::ok(); }

void BluetoothHci::hostFrame(const std::vector<uint8_t>& frame) {
    v1::Envelope envelope;
    if (!envelope.ParseFromArray(frame.data(), static_cast<int>(frame.size()))) return;
    {
        std::lock_guard<std::mutex> lock(mMutex);
        if (!mOpen) return;
        mController.hostMessage(envelope, nowMs());
    }
    deliver();
}

void BluetoothHci::channelConnected() {
    std::lock_guard<std::mutex> lock(mMutex);
    if (!mOpen) return;
    v1::Envelope envelope;
    envelope.mutable_bluetooth_use()->set_hal(true);
    const std::string bytes = envelope.SerializeAsString();
    mSendToHost(std::vector<uint8_t>(bytes.begin(), bytes.end()));
}

}  // namespace dsa::bluetooth
