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

// VkMemoryType's two members.
struct MemoryType {
    uint32_t propertyFlags;
    uint32_t heapIndex;
};

constexpr uint32_t DL = dsa::kViewDeviceLocal;
constexpr uint32_t HV = dsa::kViewHostVisible;
constexpr uint32_t HC = dsa::kViewHostCoherent;
constexpr uint32_t CA = dsa::kViewHostCached;

// The order Vulkan asks of a device's types: a type comes before every type whose flags are a
// strict superset of its own.
bool inVulkanOrder(const MemoryType* types, uint32_t count) {
    for (uint32_t x = 0; x < count; x++) {
        for (uint32_t y = 0; y < x; y++) {
            const uint32_t fx = types[x].propertyFlags;
            const uint32_t fy = types[y].propertyFlags;
            if (fx != fy && (fx & fy) == fx) return false;  // x is a strict subset of y
        }
    }
    return true;
}

// Whether the guest's list has a device-local type an app need not map.
bool hasDeviceOnly(const MemoryType* types, uint32_t count) {
    for (uint32_t i = 0; i < count; ++i) {
        if ((types[i].propertyFlags & DL) && !(types[i].propertyFlags & HV)) return true;
    }
    return false;
}

void pr7_a_driver_with_a_device_only_type_keeps_its_types() {
    const char* test = __func__;
    // The owner's Intel Arc (vulkaninfo, driver 101.9150): one heap, three types.
    const MemoryType arc[] = {{DL, 0}, {DL | HV | HC, 0}, {DL | HV | HC | CA, 0}};
    check(!dsa::planDeviceOnlyType(arc, 3, 32).added, test, "a type was added to the Arc's");
    // NVIDIA RTX 4050 Laptop: VRAM type 1, system types, and the BAR type.
    const MemoryType nvidia[] = {
        {0, 1}, {DL, 0}, {HV | HC, 1}, {HV | HC | CA, 1}, {DL | HV | HC, 0}};
    const dsa::DeviceOnlyType plan = dsa::planDeviceOnlyType(nvidia, 5, 32);
    check(!plan.added, test, "a type was added to NVIDIA's");
    // Without a plan every index and mask goes as it is.
    for (uint32_t i = 0; i < 5; ++i) {
        check(dsa::guestIndexOfHostType(i, plan) == i, test, "a host index moved");
        check(dsa::hostIndexOfGuestType(i, plan) == i, test, "a guest index moved");
        check(!dsa::isDeviceOnlyGuestType(i, plan), test, "a host type is device-only");
    }
    check(dsa::guestBitsOfHostBits(0x1F, 5, plan) == 0x1F, test, "a mask changed");
}

void pr7_a_driver_with_only_host_visible_device_types_gets_a_device_only_type() {
    const char* test = __func__;
    // A GPU that shares the host's memory and reports every device-local type host visible.
    MemoryType types[32] = {{DL | HV | HC, 0}, {DL | HV | HC | CA, 0}};
    uint32_t count = 2;
    const dsa::DeviceOnlyType plan = dsa::planDeviceOnlyType(types, count, 32);
    check(plan.added && plan.guestIndex == 0 && plan.hostSource == 0, test,
          "no device-only type before the first device-local type");
    dsa::insertDeviceOnlyType(types, &count, plan);
    check(count == 3, test, "the guest does not have one type more");
    check(types[0].propertyFlags == DL && types[0].heapIndex == 0, test,
          "the added type is not device local alone, in its source's heap");
    check(types[1].propertyFlags == (DL | HV | HC) && types[2].propertyFlags == (DL | HV | HC | CA),
          test, "the host's types did not move up by one");
    check(inVulkanOrder(types, count), test, "the guest's list is out of Vulkan's order");
    check(hasDeviceOnly(types, count), test, "the guest has no type an app need not map");
    // Indices both ways.
    check(dsa::isDeviceOnlyGuestType(0, plan), test, "guest type 0 is not device-only");
    check(dsa::hostIndexOfGuestType(0, plan) == 0, test, "the device-only type is not backed");
    check(dsa::hostIndexOfGuestType(1, plan) == 0 && dsa::hostIndexOfGuestType(2, plan) == 1,
          test, "a guest type maps to the wrong host type");
    check(dsa::guestIndexOfHostType(0, plan) == 1 && dsa::guestIndexOfHostType(1, plan) == 2,
          test, "a host type has the wrong guest index");
    // An image that may live in host type 0 may live in the device-only type too.
    check(dsa::guestBitsOfHostBits(0x1, 2, plan) == 0x3, test, "a mask of type 0 lost a type");
    check(dsa::guestBitsOfHostBits(0x2, 2, plan) == 0x4, test, "a mask of type 1 is wrong");
    check(dsa::guestBitsOfHostBits(0x3, 2, plan) == 0x7, test, "a mask of both types is wrong");
}

void pr7_the_device_only_type_goes_after_types_without_device_local() {
    const char* test = __func__;
    // Software Vulkan (lavapipe) reports one type; a driver may list system types first.
    MemoryType lavapipe[32] = {{DL | HV | HC | CA, 0}};
    uint32_t one = 1;
    const dsa::DeviceOnlyType single = dsa::planDeviceOnlyType(lavapipe, one, 32);
    dsa::insertDeviceOnlyType(lavapipe, &one, single);
    check(single.added && one == 2 && lavapipe[0].propertyFlags == DL &&
              lavapipe[1].propertyFlags == (DL | HV | HC | CA),
          test, "lavapipe's one type has no device-only twin before it");

    MemoryType types[32] = {{0, 1}, {HV | HC, 1}, {DL | HV | HC, 0}, {DL | HV | HC | CA, 0}};
    uint32_t count = 4;
    const dsa::DeviceOnlyType plan = dsa::planDeviceOnlyType(types, count, 32);
    check(plan.added && plan.guestIndex == 2 && plan.hostSource == 2, test,
          "the device-only type is not at the first device-local type");
    dsa::insertDeviceOnlyType(types, &count, plan);
    check(count == 5 && types[2].propertyFlags == DL && types[2].heapIndex == 0, test,
          "the device-only type is not at index 2 in heap 0");
    check(inVulkanOrder(types, count), test, "the guest's list is out of Vulkan's order");
    check(dsa::hostIndexOfGuestType(1, plan) == 1 && dsa::hostIndexOfGuestType(4, plan) == 3,
          test, "a type around the added one maps to the wrong host type");
}

void pr7_no_type_is_added_where_none_can_be() {
    const char* test = __func__;
    // Only system types: nothing device local to back one with.
    const MemoryType system[] = {{HV | HC, 0}, {HV | HC | CA, 0}};
    check(!dsa::planDeviceOnlyType(system, 2, 32).added, test, "a type was made up");
    // A full list: the guest's has no room.
    MemoryType full[32];
    for (auto& type : full) type = {DL | HV | HC, 0};
    check(!dsa::planDeviceOnlyType(full, 32, 32).added, test, "a 33rd type was added");
    check(!dsa::planDeviceOnlyType(full, 31, 31).added, test,
          "a type was added where another feature takes the last place");
    check(dsa::planDeviceOnlyType(full, 31, 32).added, test, "the last free place was not used");
    check(!dsa::planDeviceOnlyType<MemoryType>(nullptr, 0, 32).added, test,
          "a type was added to no types");
}

}  // namespace

int main() {
    pr3_a_heap_goes_to_the_guest_at_the_size_the_driver_reports();
    pr3_a_heap_no_gpu_can_have_is_still_replaced();
    pr7_a_driver_with_a_device_only_type_keeps_its_types();
    pr7_a_driver_with_only_host_visible_device_types_gets_a_device_only_type();
    pr7_the_device_only_type_goes_after_types_without_device_local();
    pr7_no_type_is_added_where_none_can_be();
    if (failures) {
        std::fprintf(stderr, "%d check(s) failed\n", failures);
        return 1;
    }
    std::printf("host memory view: all checks passed\n");
    return 0;
}
