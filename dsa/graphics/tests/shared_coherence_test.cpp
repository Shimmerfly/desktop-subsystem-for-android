// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// Which grants of the shared graphics memory need no flush or invalidate
// (dsa_shared_coherence.h, host patch 0054, guest/mesa 0020).

#include "dsa_shared_coherence.h"

#include <cstdio>
#include <vector>

static int failures = 0;

#define EXPECT(cond)                                                                 \
    do {                                                                             \
        if (!(cond)) {                                                               \
            std::fprintf(stderr, "%s:%d: expected %s\n", __FILE__, __LINE__, #cond); \
            ++failures;                                                              \
        }                                                                            \
    } while (0)

// The fields of VkMappedMemoryRange the rule reads.
struct Range {
    const void* memory;
    unsigned long long offset;
    unsigned long long size;
};

static void pr7_a_guest_that_asks_learns_the_host_type_is_coherent() {
    const unsigned long long offset = 37ULL * 64 * 1024;
    const unsigned long long coherent =
        dsa::answerGrantOffset(offset, dsa::kGraphicsGrantAsksCoherence, true);
    EXPECT(dsa::grantIsCoherent(coherent));
    EXPECT(dsa::grantOffset(coherent) == offset);

    const unsigned long long cached =
        dsa::answerGrantOffset(offset, dsa::kGraphicsGrantAsksCoherence, false);
    EXPECT(!dsa::grantIsCoherent(cached));
    EXPECT(dsa::grantOffset(cached) == offset);
}

static void pr7_mixed_versions_keep_sending_every_range() {
    const unsigned long long offset = 5ULL * 64 * 1024;
    // A guest that does not ask (it leaves 0 there) gets the offset alone, which its kernel
    // driver maps as before.
    EXPECT(dsa::answerGrantOffset(offset, 0, true) == offset);
    // A renderer that does not know the question answers the offset alone: not coherent.
    EXPECT(!dsa::grantIsCoherent(offset));
    EXPECT(dsa::grantOffset(offset) == offset);
}

static void pr7_only_ranges_of_coherent_grants_stay_in_the_guest() {
    dsa::CoherentGrants grants;
    int coherentGrant = 0;
    int nonCoherentGrant = 0;
    int copied = 0;
    grants.add(&coherentGrant);

    std::vector<Range> needed;
    // Nothing known coherent: the app's ranges go as they are.
    const Range copiedOnly[] = {{&copied, 0, 4096}, {&nonCoherentGrant, 0, 64}};
    EXPECT(!grants.dropCoherent(2, copiedOnly, &needed));

    // Only coherent grants: nothing goes to the host.
    const Range coherentOnly[] = {{&coherentGrant, 0, 4096}, {&coherentGrant, 8192, 64}};
    EXPECT(grants.dropCoherent(2, coherentOnly, &needed));
    EXPECT(needed.empty());

    // Mixed: the others go, in their order.
    const Range mixed[] = {{&copied, 0, 16}, {&coherentGrant, 0, 4096}, {&nonCoherentGrant, 64, 8}};
    EXPECT(grants.dropCoherent(3, mixed, &needed));
    EXPECT(needed.size() == 2);
    EXPECT(needed.size() == 2 && needed[0].memory == &copied && needed[1].memory == &nonCoherentGrant);

    // Freed memory whose handle comes back is other memory: its ranges go again.
    grants.remove(&coherentGrant);
    EXPECT(!grants.dropCoherent(2, coherentOnly, &needed));
    EXPECT(!grants.contains(&coherentGrant));
    EXPECT(!grants.dropCoherent(0, coherentOnly, &needed));
}

// A compute app's frame as Geekbench's image tests make it: write the input into mapped memory
// and flush it, record the upload, the dispatch and the copy back, submit with a fence, wait for
// the fence, invalidate the output and read it. The guest waits for the host at each call that
// goes to it with an answer; the submit is asynchronous and goes without one.
static int roundTripsOfAFrame(const dsa::CoherentGrants& grants, const void* input,
                              const void* output) {
    int trips = 0;
    std::vector<Range> needed;
    const Range flush[] = {{input, 0, 4 << 20}};
    if (!grants.dropCoherent(1, flush, &needed) || !needed.empty()) ++trips;
    ++trips;  // vkWaitForFences: the guest waits for the GPU's work, which nothing removes.
    const Range invalidate[] = {{output, 0, 4 << 20}};
    if (!grants.dropCoherent(1, invalidate, &needed) || !needed.empty()) ++trips;
    return trips;
}

static void pr3_a_compute_frame_on_coherent_shared_memory_waits_only_for_its_fence() {
    dsa::CoherentGrants grants;
    int input = 0;
    int output = 0;
    // Before: a flush and an invalidate that went to the host, besides the fence.
    EXPECT(roundTripsOfAFrame(grants, &input, &output) == 3);
    grants.add(&input);
    grants.add(&output);
    const int trips = roundTripsOfAFrame(grants, &input, &output);
    std::printf("shared_coherence_test: a compute frame's round trips to the host: 3 before, %d "
                "with coherent shared memory\n",
                trips);
    EXPECT(trips == 1);
}

static void pr7_the_grants_are_one_table_for_the_driver() {
    EXPECT(&dsa::coherentGrants() == &dsa::coherentGrants());
}

int main() {
    pr7_a_guest_that_asks_learns_the_host_type_is_coherent();
    pr7_mixed_versions_keep_sending_every_range();
    pr7_only_ranges_of_coherent_grants_stay_in_the_guest();
    pr3_a_compute_frame_on_coherent_shared_memory_waits_only_for_its_fence();
    pr7_the_grants_are_one_table_for_the_driver();
    if (failures) {
        std::fprintf(stderr, "shared_coherence_test: %d failure(s)\n", failures);
        return 1;
    }
    std::printf("shared_coherence_test: ok\n");
    return 0;
}
