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
//
// The types. The renderer puts a guest's host-visible memory in the graphics memory it shares
// with the guest (dsa_graphics_memory.h), which is a few hundred MiB at most. Memory an app
// never maps must not take it, so the guest must have a device-local type that is not host
// visible to put such memory in. Most drivers report one (the Arc's type 0, NVIDIA's VRAM
// type). Some report only host-visible types (Dozen and other drivers of a GPU that shares the
// host's memory), and then every image an app made would land in a host-visible type. For such a
// driver the renderer adds one guest type: device local and nothing else, backed by the first
// device-local host-visible host type. Memory of that type is allocated on the host as memory
// only the GPU sees: never granted, never mapped, never copied. Vulkan wants a type before every
// type whose flags are a strict superset of its own, so the new type goes before the first
// device-local type, and the guest's indices from there on are one more than the host's.

#pragma once

#include <cstdint>

namespace dsa {

// Vulkan's memory property bits this file looks at (VkMemoryPropertyFlagBits).
inline constexpr uint32_t kViewDeviceLocal = 0x1;
inline constexpr uint32_t kViewHostVisible = 0x2;
inline constexpr uint32_t kViewHostCoherent = 0x4;
inline constexpr uint32_t kViewHostCached = 0x8;

// A heap of this size or more is not a real heap: it is more than a 64-bit process can address
// (48 bits on x86-64 and arm64).
inline constexpr uint64_t kImplausibleHeapBytes = uint64_t(1) << 48;
// What such a heap is reported as, as gfxstream reported every large heap before.
inline constexpr uint64_t kFallbackHeapBytes = uint64_t(2) << 30;

// The size the guest is told for a host heap of `hostBytes`.
inline constexpr uint64_t guestHeapBytes(uint64_t hostBytes) {
    return hostBytes == 0 || hostBytes >= kImplausibleHeapBytes ? kFallbackHeapBytes : hostBytes;
}

// The device-only type the renderer adds for the guest, if it adds one.
struct DeviceOnlyType {
    bool added = false;
    // Its index in the guest's list.
    uint32_t guestIndex = 0;
    // The host type that backs it.
    uint32_t hostSource = 0;
};

// Whether the renderer adds a device-only type to the host's `count` types, `maxTypes` at most
// in the guest's list, and where. `MemoryType` has `propertyFlags`, as VkMemoryType does.
template <typename MemoryType>
DeviceOnlyType planDeviceOnlyType(const MemoryType* types, uint32_t count, uint32_t maxTypes) {
    DeviceOnlyType plan;
    if (!types || count == 0 || count >= maxTypes) return plan;
    uint32_t firstDeviceLocal = count;
    for (uint32_t i = 0; i < count; ++i) {
        const uint32_t flags = types[i].propertyFlags;
        if (!(flags & kViewDeviceLocal)) continue;
        // The driver has a device-local type an app need not map: nothing to add.
        if (!(flags & kViewHostVisible)) return plan;
        if (firstDeviceLocal == count) firstDeviceLocal = i;
    }
    // No device-local type at all: there is nothing to back one with.
    if (firstDeviceLocal == count) return plan;
    // The first device-local type backs it, and it goes just before that type: every type
    // before it lacks DEVICE_LOCAL, so none has a strict superset of its flags, and every type
    // with DEVICE_LOCAL comes after it.
    plan.added = true;
    plan.guestIndex = firstDeviceLocal;
    plan.hostSource = firstDeviceLocal;
    return plan;
}

// The guest's index of host type `host`, as the guest sees it with all its flags.
inline uint32_t guestIndexOfHostType(uint32_t host, const DeviceOnlyType& plan) {
    return plan.added && host >= plan.guestIndex ? host + 1 : host;
}

// The host type that backs guest type `guest`.
inline uint32_t hostIndexOfGuestType(uint32_t guest, const DeviceOnlyType& plan) {
    if (!plan.added || guest < plan.guestIndex) return guest;
    if (guest == plan.guestIndex) return plan.hostSource;
    return guest - 1;
}

// Whether guest type `guest` is the device-only type, whose memory only the GPU sees.
inline bool isDeviceOnlyGuestType(uint32_t guest, const DeviceOnlyType& plan) {
    return plan.added && guest == plan.guestIndex;
}

// A host type mask as the guest's: each host type at its guest index, and the device-only type
// where the mask holds the type that backs it (a resource that can live in a type can live in
// memory of it that only the GPU sees).
inline uint32_t guestBitsOfHostBits(uint32_t hostBits, uint32_t hostCount,
                                    const DeviceOnlyType& plan) {
    uint32_t bits = 0;
    for (uint32_t host = 0; host < hostCount && host < 32; ++host) {
        if (!(hostBits & (1u << host))) continue;
        const uint32_t guest = guestIndexOfHostType(host, plan);
        if (guest < 32) bits |= 1u << guest;
        if (plan.added && host == plan.hostSource) bits |= 1u << plan.guestIndex;
    }
    return bits;
}

// Turns the host's `*count` types into the guest's, in place: the device-only type goes in at
// its index, and the types from there on move up by one. `types` has room for `*count` + 1.
template <typename MemoryType>
void insertDeviceOnlyType(MemoryType* types, uint32_t* count, const DeviceOnlyType& plan) {
    if (!plan.added || plan.guestIndex > *count) return;
    const MemoryType source = types[plan.hostSource];
    for (uint32_t i = *count; i > plan.guestIndex; --i) types[i] = types[i - 1];
    types[plan.guestIndex] = source;
    types[plan.guestIndex].propertyFlags = kViewDeviceLocal;
    *count += 1;
}

}  // namespace dsa
