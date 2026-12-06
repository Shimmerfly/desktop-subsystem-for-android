// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The memory heaps and types the host renderer reports to the guest (dsa_host_memory_view.h).

#include <cstdint>
#include <cstdio>

#include "dsa_host_memory_view.h"

namespace {

int failures = 0;

void check(bool ok, const char* test, const char* what) {
    if (!ok) {
        std::fprintf(stderr, "%s: %s\n", test, what);
        failures++;
    }
}

constexpr uint64_t kGiB = uint64_t(1) << 30;

void pr3_a_heap_goes_to_the_guest_at_the_size_the_driver_reports() {
    const char* test = __func__;
    // The owner's Intel Arc: one heap of 17.96 GiB, which the guest saw as 2 GiB.
    const uint64_t arc = 19284541440ull;
    check(dsa::guestHeapBytes(arc) == arc, test, "the Arc's heap is cut");
    // NVIDIA RTX 4050 Laptop: 5.78 GiB of VRAM and 15.76 GiB of system memory.
    check(dsa::guestHeapBytes(6206521344ull) == 6206521344ull, test, "a VRAM heap is cut");
    check(dsa::guestHeapBytes(16922214400ull) == 16922214400ull, test,
          "a system memory heap is cut");
    // Small heaps were never cut and still are not.
    check(dsa::guestHeapBytes(256ull << 20) == 256ull << 20, test, "a 256 MiB heap changed");
    check(dsa::guestHeapBytes(2 * kGiB) == 2 * kGiB, test, "a 2 GiB heap changed");
    check(dsa::guestHeapBytes(2 * kGiB + 1) == 2 * kGiB + 1, test,
          "a heap just over 2 GiB is cut to 2 GiB, as gfxstream did");
}

void pr3_a_heap_no_gpu_can_have_is_still_replaced() {
    const char* test = __func__;
    check(dsa::guestHeapBytes(UINT64_MAX) == dsa::kFallbackHeapBytes, test,
          "UINT64_MAX reaches the guest");
    check(dsa::guestHeapBytes(0) == dsa::kFallbackHeapBytes, test, "a heap of 0 reaches the guest");
    check(dsa::guestHeapBytes(dsa::kImplausibleHeapBytes) == dsa::kFallbackHeapBytes, test,
          "a heap past what a 64-bit process addresses reaches the guest");
    check(dsa::guestHeapBytes(dsa::kImplausibleHeapBytes - 1) == dsa::kImplausibleHeapBytes - 1,
          test, "the largest plausible heap is replaced");
    check(dsa::kFallbackHeapBytes == 2 * kGiB, test, "the replacement is not 2 GiB");
}

}  // namespace

int main() {
    pr3_a_heap_goes_to_the_guest_at_the_size_the_driver_reports();
    pr3_a_heap_no_gpu_can_have_is_still_replaced();
    if (failures) {
        std::fprintf(stderr, "%d check(s) failed\n", failures);
        return 1;
    }
    std::printf("host memory view: all checks passed\n");
    return 0;
}
