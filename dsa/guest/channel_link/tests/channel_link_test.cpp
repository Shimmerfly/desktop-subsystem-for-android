// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// When the Bluetooth HAL subscribes to dsa-channeld: on the service manager's word that the
// daemon is registered, and on nothing else, against fake daemons on a real thread.

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <functional>
#include <memory>
#include <mutex>
#include <thread>
#include <vector>

#include "channel_link.h"
#include "test_main.h"

using dsa::guest::ChannelLink;

namespace {

// Longer than the second the HAL used to wait before it looked for the daemon again.
constexpr std::chrono::milliseconds kLongerThanAPoll{1200};

// The HAL's side: a link whose run() has its own thread, as in the HAL.
struct Hal {
    std::mutex mutex;
    std::condition_variable changed;
    std::atomic<int> connects{0};
    ChannelLink link{[](const std::vector<uint8_t>&) {},
                     [this] {
                         ++connects;
                         poke();
                     }};
    std::thread thread{[this] { link.run(); }};

    ~Hal() {
        link.stop();
        thread.join();
    }

    void poke() {
        { std::lock_guard<std::mutex> lock(mutex); }
        changed.notify_all();
    }

    // Waits for `done`, which the test expects to come at once; the bound only keeps a
    // failing test from hanging.
    bool waitFor(const std::function<bool()>& done) {
        std::unique_lock<std::mutex> lock(mutex);
        return changed.wait_for(lock, std::chrono::seconds(10), done);
    }
};

// One registration of the daemon's service.
class FakeDaemon : public ChannelLink::Daemon {
   public:
    explicit FakeDaemon(Hal& hal) : mHal(hal) {}

    bool refuses = false;
    // Dies as the subscription goes through, before the HAL has heard that it did.
    bool diesWhileSubscribing = false;

    std::atomic<int> subscriptions{0};
    std::atomic<int> links{0};
    std::atomic<int> sent{0};

    bool alive() const override { return !mDead; }

    const void* identity() const override { return this; }

    bool linkToDeath() override {
        ++links;
        return !mDead;
    }

    bool subscribe(const ChannelLink::FrameHandler&) override {
        const bool taken = !refuses && !mDead;
        if (diesWhileSubscribing) {
            mDead = true;
        }
        ++subscriptions;
        mHal.poke();
        return taken;
    }

    bool send(const std::vector<uint8_t>&) override {
        if (mDead) {
            return false;
        }
        ++sent;
        return true;
    }

    // The binder is marked dead; its death notification is the test's to deliver.
    void markDead() { mDead = true; }

   private:
    Hal& mHal;
    std::atomic<bool> mDead{false};
};

const std::vector<uint8_t> kFrame{1, 2, 3};

}  // namespace

TEST(fr26_bluetooth_the_hal_subscribes_when_the_daemon_is_registered_and_wakes_on_no_timer) {
    Hal hal;
    // No daemon yet: the HAL waits, and nothing is tried while it does.
    std::this_thread::sleep_for(kLongerThanAPoll);
    EXPECT_EQ(hal.connects.load(), 0);
    EXPECT_TRUE(hal.link.send(kFrame) == ChannelLink::Sent::kNoDaemon);

    // A daemon that refuses is tried once, then not again until it is registered again.
    auto refusing = std::make_shared<FakeDaemon>(hal);
    refusing->refuses = true;
    hal.link.registered(refusing);
    EXPECT_TRUE(hal.waitFor([&] { return refusing->subscriptions > 0; }));
    std::this_thread::sleep_for(kLongerThanAPoll);
    EXPECT_EQ(refusing->subscriptions.load(), 1);
    EXPECT_EQ(hal.connects.load(), 0);

    // The service manager reports the daemon: the HAL subscribes at once, its death watched.
    auto daemon = std::make_shared<FakeDaemon>(hal);
    hal.link.registered(daemon);
    EXPECT_TRUE(hal.waitFor([&] { return hal.connects == 1; }));
    EXPECT_EQ(daemon->subscriptions.load(), 1);
    EXPECT_EQ(daemon->links.load(), 1);
    EXPECT_TRUE(hal.link.send(kFrame) == ChannelLink::Sent::kTaken);
    EXPECT_EQ(daemon->sent.load(), 1);
}

TEST(fr26_bluetooth_a_daemon_that_starts_again_hears_the_hal_again_when_it_is_registered) {
    Hal hal;
    auto first = std::make_shared<FakeDaemon>(hal);
    hal.link.registered(first);
    EXPECT_TRUE(hal.waitFor([&] { return hal.connects == 1; }));

    // It dies: frames wait, and nothing is tried until init starts it and it registers again.
    first->markDead();
    hal.link.died();
    EXPECT_TRUE(hal.link.send(kFrame) == ChannelLink::Sent::kNoDaemon);

    // Each subscription tells the HAL, which then says what the stack holds.
    auto second = std::make_shared<FakeDaemon>(hal);
    hal.link.registered(second);
    EXPECT_TRUE(hal.waitFor([&] { return hal.connects == 2; }));
    EXPECT_TRUE(hal.link.send(kFrame) == ChannelLink::Sent::kTaken);
    EXPECT_EQ(second->sent.load(), 1);
    EXPECT_EQ(first->subscriptions.load(), 1);
}

TEST(fr26_bluetooth_the_old_daemons_late_death_leaves_the_new_one_subscribed) {
    Hal hal;
    auto first = std::make_shared<FakeDaemon>(hal);
    hal.link.registered(first);
    EXPECT_TRUE(hal.waitFor([&] { return hal.connects == 1; }));

    // The new daemon's registration comes before the old one's death notification.
    first->markDead();
    auto second = std::make_shared<FakeDaemon>(hal);
    hal.link.registered(second);
    EXPECT_TRUE(hal.waitFor([&] { return hal.connects == 2; }));
    hal.link.died();

    EXPECT_TRUE(hal.link.send(kFrame) == ChannelLink::Sent::kTaken);
    EXPECT_EQ(second->sent.load(), 1);
}

TEST(fr26_bluetooth_a_daemon_that_dies_while_subscribed_to_waits_for_its_next_registration) {
    Hal hal;
    auto dying = std::make_shared<FakeDaemon>(hal);
    dying->diesWhileSubscribing = true;
    hal.link.registered(dying);
    EXPECT_TRUE(hal.waitFor([&] { return dying->subscriptions > 0; }));
    hal.link.died();

    auto next = std::make_shared<FakeDaemon>(hal);
    hal.link.registered(next);
    EXPECT_TRUE(hal.waitFor([&] { return hal.connects > 0; }));
    // Only the daemon that lives is reported as subscribed.
    EXPECT_EQ(hal.connects.load(), 1);
    EXPECT_EQ(dying->subscriptions.load(), 1);
    EXPECT_TRUE(hal.link.send(kFrame) == ChannelLink::Sent::kTaken);
    EXPECT_EQ(next->sent.load(), 1);
}

int main() { return dsa::test::runAll(); }
