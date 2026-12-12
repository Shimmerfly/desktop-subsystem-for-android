// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// When a guest HAL subscribes to dsa-channeld: on the service manager's word that the daemon is
// registered, and on nothing else, against fake daemons on a real thread. The hwcomposer (fr3),
// the Bluetooth and GNSS HALs (fr26) and the power and health HALs (pr4) all build this link.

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

// Longer than the second the HALs used to wait before they looked for the daemon again.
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

// One registration of the daemon's service. Like the binder the service manager hands over,
// each registration is its own reference, and two registrations of one daemon share its
// identity.
class FakeDaemon : public ChannelLink::Daemon {
   public:
    explicit FakeDaemon(Hal& hal, const void* identity = nullptr) : mHal(hal), mIdentity(identity) {}
    // Let go of: the reference the registration held is released.
    ~FakeDaemon() override { mHal.poke(); }

    bool refuses = false;
    // Dies as the subscription goes through, before the HAL has heard that it did.
    bool diesWhileSubscribing = false;

    std::atomic<int> subscriptions{0};
    std::atomic<int> links{0};
    std::atomic<int> sent{0};

    bool alive() const override { return !mDead; }

    const void* identity() const override { return mIdentity != nullptr ? mIdentity : this; }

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
    const void* mIdentity;
    std::atomic<bool> mDead{false};
};

const std::vector<uint8_t> kFrame{1, 2, 3};

}  // namespace

TEST(fr3_fr26_pr4_the_hal_subscribes_when_the_daemon_is_registered_and_wakes_on_no_timer) {
    Hal hal;
    // No daemon yet, which is all a HAL the service manager refused to report to ever sees:
    // the HAL waits, and nothing is tried while it does.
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

TEST(fr3_fr26_pr4_a_daemon_that_starts_again_hears_the_hal_again_when_it_is_registered) {
    Hal hal;
    auto first = std::make_shared<FakeDaemon>(hal);
    hal.link.registered(first);
    EXPECT_TRUE(hal.waitFor([&] { return hal.connects == 1; }));

    // It dies: frames wait, and nothing is tried until init starts it and it registers again.
    first->markDead();
    hal.link.died();
    EXPECT_TRUE(hal.link.send(kFrame) == ChannelLink::Sent::kNoDaemon);

    // Each subscription tells the HAL, which then says again what the host must know.
    auto second = std::make_shared<FakeDaemon>(hal);
    hal.link.registered(second);
    EXPECT_TRUE(hal.waitFor([&] { return hal.connects == 2; }));
    EXPECT_TRUE(hal.link.send(kFrame) == ChannelLink::Sent::kTaken);
    EXPECT_EQ(second->sent.load(), 1);
    EXPECT_EQ(first->subscriptions.load(), 1);
}

TEST(fr3_fr26_pr4_the_old_daemons_late_death_leaves_the_new_one_subscribed) {
    Hal hal;
    auto first = std::make_shared<FakeDaemon>(hal);
    hal.link.registered(first);
    EXPECT_TRUE(hal.waitFor([&] { return hal.connects == 1; }));

    // The new daemon's registration comes before the old one's death notification. All death
    // notifications come to one recipient, so the late one must not cut the new subscription.
    first->markDead();
    auto second = std::make_shared<FakeDaemon>(hal);
    hal.link.registered(second);
    EXPECT_TRUE(hal.waitFor([&] { return hal.connects == 2; }));
    hal.link.died();

    EXPECT_TRUE(hal.link.send(kFrame) == ChannelLink::Sent::kTaken);
    EXPECT_EQ(second->sent.load(), 1);
    // No further registration is needed to keep it: none comes until the daemon restarts.
    std::this_thread::sleep_for(kLongerThanAPoll);
    EXPECT_EQ(hal.connects.load(), 2);
    EXPECT_TRUE(hal.link.send(kFrame) == ChannelLink::Sent::kTaken);
}

TEST(fr3_fr26_pr4_a_daemon_that_dies_while_subscribed_to_waits_for_its_next_registration) {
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

TEST(fr3_fr26_pr4_the_hal_lets_go_of_each_registration_it_is_done_with) {
    // Each registration the service manager hands over holds a reference to the daemon's
    // binder. The link keeps only the one it is subscribed to, so none piles up while the
    // daemon restarts.
    Hal hal;
    std::weak_ptr<FakeDaemon> first;
    std::weak_ptr<FakeDaemon> again;
    std::weak_ptr<FakeDaemon> second;
    {
        auto daemon = std::make_shared<FakeDaemon>(hal);
        first = daemon;
        hal.link.registered(daemon);
    }
    EXPECT_TRUE(hal.waitFor([&] { return hal.connects == 1; }));
    EXPECT_TRUE(!first.expired());

    // The same daemon handed over a second time, as the service manager does when the HAL
    // asks to hear of it while it registers: nothing new to subscribe to, and let go.
    {
        auto daemon = std::make_shared<FakeDaemon>(hal, first.lock().get());
        again = daemon;
        hal.link.registered(daemon);
    }
    // init starts the daemon again: the old registration is let go once the new one is
    // subscribed to.
    first.lock()->markDead();
    {
        auto daemon = std::make_shared<FakeDaemon>(hal);
        second = daemon;
        hal.link.registered(daemon);
    }
    EXPECT_TRUE(hal.waitFor([&] { return hal.connects == 2; }));
    EXPECT_TRUE(again.expired());
    EXPECT_TRUE(first.expired());
    EXPECT_TRUE(!second.expired());
    EXPECT_TRUE(hal.link.send(kFrame) == ChannelLink::Sent::kTaken);

    // The subscribed daemon dies: its registration is let go too.
    second.lock()->markDead();
    hal.link.died();
    EXPECT_TRUE(second.expired());

    // A registration of a daemon that dies before the HAL took it up is let go on its death.
    std::weak_ptr<FakeDaemon> stillborn;
    {
        auto daemon = std::make_shared<FakeDaemon>(hal);
        stillborn = daemon;
        daemon->markDead();
        hal.link.registered(daemon);
    }
    hal.link.died();
    EXPECT_TRUE(hal.waitFor([&] { return stillborn.expired(); }));
}

int main() { return dsa::test::runAll(); }
