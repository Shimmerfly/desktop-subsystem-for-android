// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The memory heaps and types the host renderer reports to the guest, as it changes them from
// what the host's Vulkan driver reports.
//
// The heaps. gfxstream reported every heap larger than 2 GiB as 2 GiB, to keep a driver's bogus
// size (such as UINT64_MAX) from a 32-bit guest. A DSA guest is 64-bit only, and on the owner's
// PC that turned the Intel Arc's one 17.96 GiB heap into 2 GiB. Every memory type is in that
// heap, so an app saw 2 GiB for all of its images, buffers and host-visible memory together, and
// an allocator that keeps within the heap it is told runs out long before the GPU does. 3DMark
// Wild Life, at a 4090x2300 window, stopped with "Could not get memory for an image!" while the
// GPU had nine times as much. A heap is now reported as the driver reports it. Only a size no
// heap can have (0, or more than a 64-bit process can address) is still replaced, by 2 GiB.

#pragma once

#include <cstdint>

namespace dsa {

// A heap of this size or more is not a real heap: it is more than a 64-bit process can address
// (48 bits on x86-64 and arm64).
inline constexpr uint64_t kImplausibleHeapBytes = uint64_t(1) << 48;
// What such a heap is reported as, as gfxstream reported every large heap before.
inline constexpr uint64_t kFallbackHeapBytes = uint64_t(2) << 30;

// The size the guest is told for a host heap of `hostBytes`.
inline constexpr uint64_t guestHeapBytes(uint64_t hostBytes) {
    return hostBytes == 0 || hostBytes >= kImplausibleHeapBytes ? kFallbackHeapBytes : hostBytes;
}

}  // namespace dsa
