// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// When the renderer's trim thread looks (dsa_trim_wake.h), run on the build machine.

#include "dsa_trim_wake.h"

#include <atomic>
#include <chrono>
#include <cstdio>
#include <thread>

static int failures = 0;

#define EXPECT(cond)                                                                \
    do {                                                                            \
        if (!(cond)) {                                                              \
            std::fprintf(stderr, "%s:%d: expected %s\n", __FILE__, __LINE__, #cond); \
            ++failures;                                                             \
        }                                                                           \
    } while (0)

using std::chrono::milliseconds;
using Wait = dsa::TrimWake::Wait;

// Waits up to `limit` for `done`.
template <typename Done>
static bool within(milliseconds limit, Done done) {
    const auto end = std::chrono::steady_clock::now() + limit;
    while (std::chrono::steady_clock::now() < end) {
        if (done()) {
            return true;
        }
        std::this_thread::sleep_for(milliseconds(5));
    }
    return done();
}

// nfr3: a look that leaves nothing waiting puts the thread to sleep with no time limit; one that
// leaves something, or during which work came, looks again a second later.
static void nfr3_the_trim_waits_without_a_limit_once_nothing_waits() {
    EXPECT(dsa::TrimWake::after(false, false) == Wait::Forever);
    EXPECT(dsa::TrimWake::after(true, false) == Wait::Interval);
    EXPECT(dsa::TrimWake::after(false, true) == Wait::Interval);
    EXPECT(dsa::TrimWake::after(true, true) == Wait::Interval);
    EXPECT(dsa::TrimWake::kInterval == milliseconds(1000));
}

// nfr3: with no work, the trim never looks, however long the renderer runs; it sleeps.
static void nfr3_with_no_new_work_the_trim_never_looks() {
    dsa::TrimWake wake;
    std::atomic<unsigned> looks{0};
    std::thread thread([&] {
        wake.run([&] {
            looks++;
            return false;
        });
    });
    EXPECT(within(milliseconds(2000), [&] { return wake.asleep(); }));
    std::this_thread::sleep_for(milliseconds(2500));
    EXPECT(looks.load() == 0);
    EXPECT(wake.asleep());
    wake.stop();
    thread.join();
    EXPECT(looks.load() == 0);
}

// nfr3: work wakes the sleeping trim at once for one look; once that look leaves nothing
// waiting, it sleeps again and looks no more.
static void nfr3_work_makes_one_look_and_the_trim_sleeps_again() {
    dsa::TrimWake wake;
    std::atomic<unsigned> looks{0};
    std::thread thread([&] {
        wake.run([&] {
            looks++;
            return false;
        });
    });
    EXPECT(within(milliseconds(2000), [&] { return wake.asleep(); }));
    wake.work();
    EXPECT(within(milliseconds(500), [&] { return looks.load() == 1; }));
    EXPECT(within(milliseconds(500), [&] { return wake.asleep(); }));
    std::this_thread::sleep_for(milliseconds(2500));
    EXPECT(looks.load() == 1);
    wake.stop();
    thread.join();
}

// nfr3: while a look leaves something waiting (a close delay, the GPU, the guest), the trim looks
// once a second, and stops once nothing waits.
static void nfr3_the_trim_looks_each_second_only_while_something_waits() {
    dsa::TrimWake wake;
    std::atomic<unsigned> looks{0};
    std::atomic<unsigned> waitingFor{2};
    std::thread thread([&] {
        wake.run([&] {
            looks++;
            unsigned left = waitingFor.load();
            if (left > 0) {
                waitingFor.store(left - 1);
            }
            return left > 0;
        });
    });
    EXPECT(within(milliseconds(2000), [&] { return wake.asleep(); }));
    const auto start = std::chrono::steady_clock::now();
    wake.work();
    // The first look at once, then two more a second apart: the third finds nothing waiting.
    EXPECT(within(milliseconds(4000), [&] { return looks.load() == 3 && wake.asleep(); }));
    EXPECT(std::chrono::steady_clock::now() - start >= milliseconds(1900));
    std::this_thread::sleep_for(milliseconds(2500));
    EXPECT(looks.load() == 3);
    wake.stop();
    thread.join();
}

// nfr3: work said many times while the trim looks costs one more look a second later, not one
// look for each.
static void nfr3_work_said_often_costs_one_look_a_second() {
    dsa::TrimWake wake;
    std::atomic<unsigned> looks{0};
    std::thread thread([&] {
        wake.run([&] {
            looks++;
            return false;
        });
    });
    EXPECT(within(milliseconds(2000), [&] { return wake.asleep(); }));
    const auto start = std::chrono::steady_clock::now();
    while (std::chrono::steady_clock::now() - start < milliseconds(2500)) {
        wake.work();
        std::this_thread::sleep_for(milliseconds(1));
    }
    // About one look a second over two and a half seconds of work.
    const unsigned busy = looks.load();
    EXPECT(busy >= 2 && busy <= 4);
    wake.stop();
    thread.join();
}

// A stop ends a thread that sleeps with no time limit at once.
static void nfr3_a_stop_ends_the_sleeping_trim() {
    dsa::TrimWake wake;
    std::thread thread([&] { wake.run([] { return false; }); });
    EXPECT(within(milliseconds(2000), [&] { return wake.asleep(); }));
    const auto start = std::chrono::steady_clock::now();
    wake.stop();
    thread.join();
    EXPECT(std::chrono::steady_clock::now() - start < milliseconds(500));
}

int main() {
    nfr3_the_trim_waits_without_a_limit_once_nothing_waits();
    nfr3_with_no_new_work_the_trim_never_looks();
    nfr3_work_makes_one_look_and_the_trim_sleeps_again();
    nfr3_the_trim_looks_each_second_only_while_something_waits();
    nfr3_work_said_often_costs_one_look_a_second();
    nfr3_a_stop_ends_the_sleeping_trim();
    if (failures != 0) {
        std::fprintf(stderr, "%d trim wake expectation(s) failed\n", failures);
        return 1;
    }
    std::printf("trim wake: all expectations held\n");
    return 0;
}
