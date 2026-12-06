// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The graphics memory the host shares with the guest (dsa_graphics_memory.h): the renderer's
// allocator, which backs a piece of the window for each grant and drops it once the guest lets
// go, and the guest kernel's grants, over a fake table, fake slots and a fake platform, run on
// the build machine.

#include "dsa_graphics_memory.h"

#include <cstdint>
#include <cstdio>
#include <cstring>
#include <map>
#include <optional>
#include <vector>

static int failures = 0;

#define EXPECT(cond)                                                                \
    do {                                                                            \
        if (!(cond)) {                                                              \
            std::fprintf(stderr, "%s:%d: expected %s\n", __FILE__, __LINE__, #cond); \
            ++failures;                                                             \
        }                                                                           \
    } while (0)

constexpr uint64_t kMiB = 1024 * 1024;
constexpr uint64_t kGiB = 1024 * kMiB;
constexpr uint64_t kGranule = dsa::kGraphicsGranule;

// The platform's fake: what it backs now and what it was asked. Nothing touches the window's
// memory, so the window is only an address range here.
struct FakeHost {
    std::map<uint64_t, uint64_t> pieces;
    uint64_t backed = 0;
    // What the host can still commit; 0 for no limit.
    uint64_t limit = 0;
    // A cap the user set; 0 for none.
    uint64_t cap = 0;
    int grows = 0;
    int shrinks = 0;
    int localUnmaps = 0;
};

static int fakeGrow(void* context, uint64_t offset, uint64_t length) {
    FakeHost* host = static_cast<FakeHost*>(context);
    ++host->grows;
    if (host->cap && host->backed + length > host->cap) return dsa::kGrowCapReached;
    if (host->limit && host->backed + length > host->limit) return dsa::kGrowCommitRefused;
    if (host->pieces.count(offset)) return dsa::kGrowFailed;
    host->pieces[offset] = length;
    host->backed += length;
    return dsa::kGrowDone;
}

static void fakeShrink(void* context, uint64_t offset, int tell) {
    FakeHost* host = static_cast<FakeHost*>(context);
    if (!tell) {
        ++host->localUnmaps;
        return;
    }
    ++host->shrinks;
    auto it = host->pieces.find(offset);
    if (it == host->pieces.end()) return;
    host->backed -= it->second;
    host->pieces.erase(it);
}

// The table and slots the service makes, as this process's memory, and a window of `length`.
struct FakeVm {
    std::vector<uint8_t> grants = std::vector<uint8_t>(dsa::kGrantsTableBytes, 0);
    std::vector<uint8_t> slots = std::vector<uint8_t>(dsa::kReleaseSlotBytes, 0);
    uint64_t length;
    // Never touched: an address range only.
    uint8_t* window = reinterpret_cast<uint8_t*>(static_cast<uintptr_t>(0x100000000ull));

    explicit FakeVm(uint64_t windowLength, uint64_t id = 0x51) : length(windowLength) {
        dsa::writeGrantsHeader(grants.data(), id, windowLength);
    }

    dsa::GuestGrantTable guest() { return dsa::GuestGrantTable(slots.data(), grants.data()); }
};

static bool attach(dsa::GraphicsMemory& memory, FakeVm& vm, FakeHost& host,
                   const std::vector<std::pair<uint64_t, uint64_t>>& pieces = {}) {
    std::vector<uint64_t> offsets;
    std::vector<uint64_t> lengths;
    for (const auto& piece : pieces) {
        offsets.push_back(piece.first);
        lengths.push_back(piece.second);
    }
    memory.seedKeys(7);
    return memory.attach(vm.grants.data(), vm.grants.size(), vm.slots.data(), vm.slots.size(),
                         vm.window, vm.length, offsets.data(), lengths.data(),
                         static_cast<uint32_t>(offsets.size()), fakeGrow, fakeShrink, &host);
}

// pr7: no fixed cap: a game's host-visible memory grows far past the 512 MiB the region once
// was, every allocation in the window, none copied, while the host has memory.
static void pr7_the_window_grows_past_512_mib_without_the_copy_path() {
    FakeVm vm(16 * kGiB);
    FakeHost host;
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, vm, host));
    for (int block = 0; block < 48; ++block) {
        dsa::GrantRefusal why = dsa::GrantRefusal::NotRefused;
        auto grant = memory.allocate(64 * kMiB, 100, &why);
        EXPECT(grant.has_value());
        EXPECT(why == dsa::GrantRefusal::NotRefused);
    }
    EXPECT(host.backed == 3 * kGiB);
    EXPECT(memory.stats().committedBytes == 3 * kGiB);
    EXPECT(memory.stats().regionBytes == 16 * kGiB);
}

// pr7: a grant's memory is backed before its key is written, so the guest never touches a
// page that is not committed; a grant is whole granules.
static void pr7_a_grant_is_backed_before_the_guest_can_see_it() {
    FakeVm vm(kGiB);
    FakeHost host;
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, vm, host));
    auto grant = memory.allocate(100, 100);
    EXPECT(grant && grant->length == kGranule && grant->offset % kGranule == 0);
    EXPECT(host.pieces.count(grant->offset) && host.pieces[grant->offset] == kGranule);
    EXPECT(memory.pointer(grant->offset) == vm.window + grant->offset);
    EXPECT(memory.offsetOf(vm.window + grant->offset + 5) == grant->offset + 5);
}

// pr7: when the platform cannot back a piece the allocation takes the copy path, and nothing of
// it stays: the cap set in the settings, the host's commit limit, or anything else.
static void pr7_a_piece_the_host_will_not_back_takes_the_copy_path() {
    FakeVm vm(kGiB);
    FakeHost host;
    host.cap = 64 * kMiB;
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, vm, host));
    EXPECT(memory.allocate(48 * kMiB, 100).has_value());
    dsa::GrantRefusal why = dsa::GrantRefusal::NotRefused;
    EXPECT(!memory.allocate(32 * kMiB, 100, &why).has_value());
    EXPECT(why == dsa::GrantRefusal::CapReached);
    host.cap = 0;
    host.limit = 64 * kMiB;
    EXPECT(!memory.allocate(32 * kMiB, 100, &why).has_value());
    EXPECT(why == dsa::GrantRefusal::CommitFailed);
    // The refused ranges went back: what fits still gets the next free range.
    auto small = memory.allocate(16 * kMiB, 100, &why);
    EXPECT(small && small->offset == 48 * kMiB);
    EXPECT(!memory.allocate(2 * kGiB, 100, &why).has_value());
    EXPECT(why == dsa::GrantRefusal::TooLarge);
    EXPECT(std::strstr(dsa::grantRefusalText(dsa::GrantRefusal::CapReached), "cap") != nullptr);
}

// nfr2: a grant the guest let go of gives its memory back, commit and pages, while the VM
// runs; its range is granted again only with new memory.
static void nfr2_a_grant_let_go_gives_its_memory_back_while_the_vm_runs() {
    FakeVm vm(kGiB);
    FakeHost host;
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, vm, host));
    auto guest = vm.guest();
    auto grant = memory.allocate(256 * kMiB, 100);
    EXPECT(grant && guest.bind(1, grant->offset, grant->length, grant->key) == 0);
    EXPECT(host.backed == 256 * kMiB);
    // The app frees it: the guest lets go first, then the renderer revokes.
    EXPECT(guest.release(1, grant->offset) == 0);
    memory.release(grant->offset);
    EXPECT(memory.reclaim() == 256 * kMiB);
    EXPECT(host.backed == 0 && host.shrinks == 1);
    EXPECT(memory.stats().committedBytes == 0);
    // The same range again: new memory, asked for again.
    auto again = memory.allocate(16 * kMiB, 101);
    EXPECT(again && again->offset == grant->offset);
    EXPECT(host.grows == 2 && host.backed == 16 * kMiB);
}

// pr7: the guest maps only a grant it has the key of, at its offset and length; one file holds
// a grant at a time; a revoked grant cannot be bound.
static void pr7_the_guest_maps_only_a_grant_it_has_the_key_of() {
    FakeVm vm(kGiB);
    FakeHost host;
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, vm, host));
    auto guest = vm.guest();
    auto a = memory.allocate(kMiB, 100);
    auto b = memory.allocate(kMiB, 200);
    EXPECT(a && b);
    EXPECT(guest.bind(1, a->offset, a->length, b->key) == 13);
    EXPECT(guest.bind(1, a->offset, a->length + kGranule, a->key) == 13);
    EXPECT(guest.bind(1, b->offset, b->length, a->key) == 13);
    EXPECT(guest.bind(1, a->offset, a->length, a->key) == 0);
    EXPECT(guest.bind(2, a->offset, a->length, a->key) == 16);
    EXPECT(guest.mayMap(1, a->offset, a->length) && !guest.mayMap(2, a->offset, kGranule));
    EXPECT(!guest.mayMap(1, b->offset, kGranule));
    memory.release(b->offset);
    EXPECT(guest.bind(2, b->offset, b->length, b->key) == 13);
}

// pr7: a grant the guest holds is neither dropped nor granted again until it lets go.
static void pr7_a_held_grant_is_not_dropped_or_granted_again_until_the_guest_lets_go() {
    FakeVm vm(4 * kMiB);
    FakeHost host;
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, vm, host));
    auto guest = vm.guest();
    auto grant = memory.allocate(4 * kMiB, 100);
    EXPECT(grant && guest.bind(1, grant->offset, grant->length, grant->key) == 0);
    memory.release(grant->offset);
    EXPECT(memory.reclaim() == 0);
    EXPECT(host.backed == 4 * kMiB && host.shrinks == 0);
    dsa::GrantRefusal why = dsa::GrantRefusal::NotRefused;
    EXPECT(!memory.allocate(kGranule, 101, &why).has_value() && why == dsa::GrantRefusal::Full);
    EXPECT(memory.stats().heldBytes == 4 * kMiB);
    guest.close(1);
    EXPECT(memory.reclaim() == 4 * kMiB);
    EXPECT(host.backed == 0);
    EXPECT(memory.allocate(kGranule, 101).has_value());
}

// pr7: a process that ends gives back every grant it had.
static void pr7_an_ended_process_gives_back_every_grant() {
    FakeVm vm(kGiB);
    FakeHost host;
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, vm, host));
    memory.allocate(kMiB, 100);
    memory.allocate(2 * kMiB, 100);
    auto other = memory.allocate(kMiB, 200);
    memory.releaseOwner(100);
    EXPECT(memory.reclaim() == 3 * kMiB);
    EXPECT(host.backed == kMiB && host.pieces.count(other->offset));
}

// pr7: the renderer that starts again takes the table over: every grant is revoked, the
// pieces the guest no longer holds (and any no grant names) go back at once, and the one the
// guest holds goes back once it lets go.
static void pr7_a_restarted_renderer_recovers_every_piece() {
    FakeVm vm(kGiB);
    FakeHost host;
    std::vector<std::pair<uint64_t, uint64_t>> pieces;
    uint64_t heldAt = 0;
    {
        dsa::GraphicsMemory before;
        EXPECT(attach(before, vm, host));
        auto guest = vm.guest();
        auto held = before.allocate(kMiB, 100);
        auto idle = before.allocate(2 * kMiB, 100);
        EXPECT(held && idle && guest.bind(1, held->offset, held->length, held->key) == 0);
        heldAt = held->offset;
        // A piece backed for a grant the old renderer never wrote (it ended in between).
        EXPECT(fakeGrow(&host, 512 * kMiB, kMiB) == dsa::kGrowDone);
        for (const auto& piece : host.pieces) pieces.push_back(piece);
        EXPECT(host.backed == 4 * kMiB);
        // The renderer ends: its process's views go, nothing is told.
    }
    host.shrinks = 0;
    dsa::GraphicsMemory after;
    EXPECT(attach(after, vm, host, pieces));
    EXPECT(host.shrinks == 2);
    EXPECT(host.backed == kMiB && host.pieces.count(heldAt));
    EXPECT(after.stats().heldBytes == kMiB && after.stats().grants == 0);
    // The held range is not granted again while the guest holds it.
    for (int i = 0; i < 4; ++i) {
        auto grant = after.allocate(kMiB, 300);
        EXPECT(grant && (grant->offset + grant->length <= heldAt || grant->offset >= heldAt + kMiB));
    }
    // The guest lets go of it (its kernel writes "released" in the slot, and its note wakes the
    // trim): it goes back too.
    bool found = false;
    for (uint64_t slot = 0; slot < dsa::kGrantSlots; ++slot) {
        const uint8_t* at =
            vm.grants.data() + dsa::kGrantsHeaderBytes + slot * dsa::kGrantEntryBytes;
        if (dsa::sharedLoad(at + dsa::kGrantOffsetAt) == heldAt &&
            dsa::sharedLoad(at + dsa::kGrantLengthAt) == kMiB) {
            found = true;
            dsa::sharedStore(vm.slots.data() + slot * 8,
                             dsa::slotValue(dsa::sharedLoad(at + dsa::kGrantSeqAt),
                                            dsa::kSlotReleased));
        }
    }
    EXPECT(found);
    EXPECT(after.reclaim() == kMiB);
    EXPECT(!host.pieces.count(heldAt));
}

// nfr2: nothing grows or shrinks on its own: only an allocation backs a piece, and only a
// release the guest confirmed drops one.
static void nfr2_nothing_grows_or_shrinks_without_an_allocation_or_a_release() {
    FakeVm vm(kGiB);
    FakeHost host;
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, vm, host));
    EXPECT(memory.reclaim() == 0);
    (void)memory.stats();
    EXPECT(host.grows == 0 && host.shrinks == 0);
    auto grant = memory.allocate(kMiB, 100);
    EXPECT(host.grows == 1 && host.shrinks == 0);
    EXPECT(memory.reclaim() == 0 && host.shrinks == 0);
    memory.release(grant->offset);
    EXPECT(memory.reclaim() == kMiB && host.shrinks == 1);
}

// pr7: a window taken over by the next boot's table lets the old pieces go here only: the
// service dropped them with the VM, and their offsets may be the new VM's pieces.
static void pr7_the_next_boot_unmaps_the_last_boots_pieces_here_only() {
    FakeVm first(kGiB, 1);
    FakeHost host;
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, first, host));
    memory.allocate(kMiB, 100);
    memory.allocate(kMiB, 100);
    FakeVm second(kGiB, 2);
    FakeHost next;
    EXPECT(attach(memory, second, next));
    EXPECT(host.localUnmaps == 2 && host.shrinks == 0);
    EXPECT(memory.regionId() == 2);
}

static void pr7_a_table_that_is_not_the_services_is_refused() {
    FakeVm vm(kGiB);
    FakeHost host;
    dsa::GraphicsMemory memory;
    vm.grants[0] = 'X';
    EXPECT(!attach(memory, vm, host));
    FakeVm other(kGiB);
    other.length = 2 * kGiB;
    EXPECT(!attach(memory, other, host));
    EXPECT(!memory.attached());
    dsa::GrantRefusal why = dsa::GrantRefusal::NotRefused;
    EXPECT(!memory.allocate(kMiB, 1, &why).has_value() && why == dsa::GrantRefusal::NoRegion);
}

// pr7: a staging copy the guest names stays inside a live grant of its own process.
static void pr7_a_staging_copy_stays_inside_its_own_grant() {
    FakeVm vm(kGiB);
    FakeHost host;
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, vm, host));
    auto grant = memory.allocate(2 * kMiB, 100);
    uint8_t* at = memory.pointer(grant->offset);
    EXPECT(memory.owns(at, 2 * kMiB, 100));
    EXPECT(memory.owns(at + kMiB, kMiB, 100));
    EXPECT(!memory.owns(at + kMiB, kMiB + 1, 100));
    EXPECT(!memory.owns(at, kMiB, 200));
    memory.release(grant->offset);
    EXPECT(!memory.owns(at, kMiB, 100));
}

static void pr7_the_layout_is_the_kernels() {
    EXPECT(dsa::kGraphicsGranule == 65536);
    EXPECT(std::memcmp(dsa::kGrantsMagic, "DSAGRNT2", 8) == 0);
    EXPECT(dsa::kGrantsHeaderBytes == 64 && dsa::kGrantEntryBytes == 64);
    EXPECT(dsa::kGrantSlots == 16383 && dsa::kGrantsTableBytes == kMiB);
    EXPECT(dsa::kReleaseSlotBytes == 128 * 1024);
    EXPECT(dsa::slotValue(5, dsa::kSlotBound) == 21 && dsa::slotValue(5, dsa::kSlotReleased) == 22);
}

// nfr1: a staging grant is the next MiB up from its copy, and only one up to 16 MiB stays with
// its device: a 4096x4096 capture's 64 MiB goes back once its copy is done, while a 4K video
// picture and a 2560x1440 window, which come in streams, keep theirs.
static void nfr1_a_staging_grant_larger_than_16_mib_is_not_kept() {
    EXPECT(dsa::stagingGrantBytes(1) == kMiB);
    EXPECT(dsa::stagingGrantBytes(kMiB) == kMiB);
    EXPECT(dsa::stagingGrantBytes(kMiB + 1) == 2 * kMiB);
    const uint64_t display = dsa::stagingGrantBytes(4096ull * 4096 * 4);
    EXPECT(display == 64 * kMiB);
    EXPECT(!dsa::keepStagingGrant(display));
    EXPECT(dsa::keepStagingGrant(dsa::stagingGrantBytes(3840ull * 2160 * 3 / 2)));
    EXPECT(dsa::keepStagingGrant(dsa::stagingGrantBytes(2560ull * 1440 * 4)));
    EXPECT(dsa::keepStagingGrant(16 * kMiB));
    EXPECT(!dsa::keepStagingGrant(17 * kMiB));
}

static int s_revoke_wakes = 0;
static void countRevokeWake() { ++s_revoke_wakes; }

// nfr3: a revoke wakes the trim once; a grant the guest let go of first needs no note from the
// guest kernel.
static void nfr3_a_revoke_wakes_the_trim_and_a_grant_let_go_first_needs_no_note() {
    FakeVm vm(kGiB);
    FakeHost host;
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, vm, host));
    memory.setRevokeWake(countRevokeWake);
    s_revoke_wakes = 0;
    auto guest = vm.guest();
    auto grant = memory.allocate(kMiB, 100);
    EXPECT(guest.bind(1, grant->offset, grant->length, grant->key) == 0);
    EXPECT(guest.release(1, grant->offset) == 0);
    EXPECT(guest.notes() == 0);
    memory.release(grant->offset);
    EXPECT(s_revoke_wakes == 1);
    memory.release(grant->offset);
    EXPECT(s_revoke_wakes == 1);
    EXPECT(memory.reclaim() == kMiB);
    memory.setRevokeWake(nullptr);
}

// nfr3: a grant revoked while the guest holds it comes back on the guest kernel's note, which
// it sends because it finds the key gone when it lets go.
static void nfr3_the_guest_kernel_tells_the_renderer_when_it_lets_go_of_a_revoked_grant() {
    FakeVm vm(kGiB);
    FakeHost host;
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, vm, host));
    auto guest = vm.guest();
    auto grant = memory.allocate(kMiB, 100);
    EXPECT(guest.bind(1, grant->offset, grant->length, grant->key) == 0);
    memory.release(grant->offset);
    EXPECT(memory.reclaim() == 0);
    guest.close(1);
    EXPECT(guest.notes() == 1);
    EXPECT(memory.reclaim() == kMiB);
}

int main() {
    pr7_the_window_grows_past_512_mib_without_the_copy_path();
    pr7_a_grant_is_backed_before_the_guest_can_see_it();
    pr7_a_piece_the_host_will_not_back_takes_the_copy_path();
    nfr2_a_grant_let_go_gives_its_memory_back_while_the_vm_runs();
    pr7_the_guest_maps_only_a_grant_it_has_the_key_of();
    pr7_a_held_grant_is_not_dropped_or_granted_again_until_the_guest_lets_go();
    pr7_an_ended_process_gives_back_every_grant();
    pr7_a_restarted_renderer_recovers_every_piece();
    nfr2_nothing_grows_or_shrinks_without_an_allocation_or_a_release();
    pr7_the_next_boot_unmaps_the_last_boots_pieces_here_only();
    pr7_a_table_that_is_not_the_services_is_refused();
    pr7_a_staging_copy_stays_inside_its_own_grant();
    pr7_the_layout_is_the_kernels();
    nfr1_a_staging_grant_larger_than_16_mib_is_not_kept();
    nfr3_a_revoke_wakes_the_trim_and_a_grant_let_go_first_needs_no_note();
    nfr3_the_guest_kernel_tells_the_renderer_when_it_lets_go_of_a_revoked_grant();
    if (failures) {
        std::fprintf(stderr, "%d failures\n", failures);
        return 1;
    }
    std::puts("graphics memory: all passed");
    return 0;
}
