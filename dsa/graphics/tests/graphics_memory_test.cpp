// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The graphics memory the host shares with the guest (dsa_graphics_memory.h): the renderer's
// allocator, which backs a piece of the window for each grant and drops it once the guest lets
// go, and the guest kernel's grants, over a fake table, fake slots and a fake platform, run on
// the build machine.

#include "dsa_graphics_memory.h"

#include <algorithm>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <map>
#include <optional>
#include <random>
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
    // The table's units backed past the first, and what was asked of them. `tableLimit` is how
    // many units past the first the host still commits; -1 for no limit.
    uint64_t tableUnits = 1;
    int tableGrows = 0;
    int tableShrinks = 0;
    int tableLocalUnmaps = 0;
    int tableLimit = -1;
    // The fake VM's table and slots, which a new unit clears as new memory would read.
    std::vector<uint8_t>* grants = nullptr;
    std::vector<uint8_t>* slots = nullptr;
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

static int fakeGrowTable(void* context, uint64_t unit) {
    FakeHost* host = static_cast<FakeHost*>(context);
    ++host->tableGrows;
    if (unit != host->tableUnits) return dsa::kGrowFailed;
    if (host->tableLimit >= 0 && static_cast<int>(host->tableUnits - 1) >= host->tableLimit) {
        return dsa::kGrowCommitRefused;
    }
    if (host->grants) {
        std::memset(host->grants->data() + unit * dsa::kUnitTableBytes, 0, dsa::kUnitTableBytes);
        std::memset(host->slots->data() + unit * dsa::kUnitSlotBytes, 0, dsa::kUnitSlotBytes);
    }
    ++host->tableUnits;
    return dsa::kGrowDone;
}

static void fakeShrinkTable(void* context, uint64_t unit, int tell) {
    FakeHost* host = static_cast<FakeHost*>(context);
    if (!tell) {
        ++host->tableLocalUnmaps;
        return;
    }
    ++host->tableShrinks;
    if (unit + 1 == host->tableUnits) --host->tableUnits;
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

// The table and slots the service makes, as this process's memory with room for every unit
// they may grow to, and a window of `length`.
struct FakeVm {
    std::vector<uint8_t> grants;
    std::vector<uint8_t> slots;
    uint64_t length;
    // Never touched: an address range only.
    uint8_t* window = reinterpret_cast<uint8_t*>(static_cast<uintptr_t>(0x100000000ull));

    explicit FakeVm(uint64_t windowLength, uint64_t id = 0x51)
        : grants(dsa::tableUnitsMax(windowLength) * dsa::kUnitTableBytes, 0),
          slots(dsa::tableUnitsMax(windowLength) * dsa::kUnitSlotBytes, 0),
          length(windowLength) {
        dsa::writeGrantsHeader(grants.data(), id, windowLength);
    }

    // Entry `slot` of the table, and its release slot.
    uint8_t* entry(uint64_t slot) { return grants.data() + dsa::grantEntryAt(slot); }
    uint8_t* slot(uint64_t slot) { return slots.data() + dsa::releaseSlotAt(slot); }

    dsa::GuestGrantTable guest() { return dsa::GuestGrantTable(slots.data(), grants.data()); }
};

// `cap` is the cap the renderer is told of (0: none, as before it was told one).
static bool attach(dsa::GraphicsMemory& memory, FakeVm& vm, FakeHost& host,
                   const std::vector<std::pair<uint64_t, uint64_t>>& pieces = {},
                   uint64_t cap = 0) {
    std::vector<uint64_t> offsets;
    std::vector<uint64_t> lengths;
    for (const auto& piece : pieces) {
        offsets.push_back(piece.first);
        lengths.push_back(piece.second);
    }
    memory.seedKeys(7);
    host.grants = &vm.grants;
    host.slots = &vm.slots;
    return memory.attach(vm.grants.data(), vm.grants.size(), vm.slots.data(), vm.slots.size(),
                         host.tableUnits, vm.window, vm.length, cap, offsets.data(),
                         lengths.data(), static_cast<uint32_t>(offsets.size()), fakeGrow,
                         fakeShrink, fakeGrowTable, fakeShrinkTable, &host);
}

// The window the service makes for a cap: the cap's layout, as the power of two a bar is
// (dsa-host-core's pr7 tests check the service's side gives the same).
static uint64_t cappedWindow(uint64_t cap) {
    uint64_t window = 1;
    while (window < dsa::capLayoutBytes(cap)) window <<= 1;
    return window;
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
    for (uint64_t slot = 0; slot < dsa::sharedLoad(vm.grants.data() + dsa::kGrantsSlotsAt);
         ++slot) {
        const uint8_t* at = vm.entry(slot);
        if (dsa::sharedLoad(at + dsa::kGrantOffsetAt) == heldAt &&
            dsa::sharedLoad(at + dsa::kGrantLengthAt) == kMiB) {
            found = true;
            dsa::sharedStore(vm.slot(slot),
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
    EXPECT(std::memcmp(dsa::kGrantsMagic, "DSAGRNT3", 8) == 0);
    EXPECT(dsa::kGrantsHeaderBytes == 64 && dsa::kGrantEntryBytes == 64);
    EXPECT(dsa::kUnitSlots == 8192 && dsa::kUnitTableBytes == 512 * 1024);
    EXPECT(dsa::kUnitSlotBytes == 64 * 1024 && dsa::kTableUnitBytes == 576 * 1024);
    EXPECT(dsa::grantEntryAt(0) == 64 && dsa::releaseSlotAt(0) == 8);
    EXPECT(dsa::tableSlots(1) == 8191 && dsa::tableSlots(2) == 16383);
    EXPECT(dsa::tableUnitOf(8190) == 0 && dsa::tableUnitOf(8191) == 1);
    EXPECT(dsa::slotValue(5, dsa::kSlotBound) == 21 && dsa::slotValue(5, dsa::kSlotReleased) == 22);
}

// pr7: the table is never what refuses a grant while the window has room: it may grow to hold
// a grant of one granule, the smallest, for every granule of the window.
static void pr7_the_table_holds_a_grant_of_every_granule_of_the_window() {
    for (uint64_t window = 16 * kMiB; window <= 1024 * kGiB; window *= 2) {
        EXPECT(dsa::tableSlots(dsa::tableUnitsMax(window)) >= window / kGranule);
    }
}

// pr7: past the 16383 grants the table once held, every allocation still gets a grant: the
// table grows by a unit when every entry is in use, none copied, and the guest finds a grant
// in the new unit.
static void pr7_the_table_grows_past_16383_grants_without_the_copy_path() {
    FakeVm vm(4 * kGiB);
    FakeHost host;
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, vm, host));
    EXPECT(dsa::sharedLoad(vm.grants.data() + dsa::kGrantsSlotsAt) == 8191);
    std::vector<dsa::GraphicsGrant> grants;
    for (int i = 0; i < 16400; ++i) {
        dsa::GrantRefusal why = dsa::GrantRefusal::NotRefused;
        auto grant = memory.allocate(kGranule, 100, &why);
        EXPECT(grant.has_value() && why == dsa::GrantRefusal::NotRefused);
        if (grant) grants.push_back(*grant);
    }
    EXPECT(grants.size() == 16400);
    EXPECT(host.tableUnits == 3 && host.tableGrows == 2);
    EXPECT(memory.stats().tableUnits == 3 && memory.stats().grants == 16400);
    EXPECT(dsa::sharedLoad(vm.grants.data() + dsa::kGrantsSlotsAt) == 24575);
    auto guest = vm.guest();
    EXPECT(guest.bind(1, grants.back().offset, grants.back().length, grants.back().key) == 0);
    EXPECT(guest.mayMap(1, grants.back().offset, kGranule));
}

// nfr2: a unit of the table none of whose entries is in use goes back while the VM runs, the
// last first; a unit with an entry the guest still holds stays until it lets go.
static void nfr2_a_table_unit_let_go_returns_its_commit_while_the_vm_runs() {
    FakeVm vm(4 * kGiB);
    FakeHost host;
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, vm, host));
    std::vector<dsa::GraphicsGrant> grants;
    for (int i = 0; i < 16400; ++i) grants.push_back(*memory.allocate(kGranule, 100));
    EXPECT(host.tableUnits == 3);
    auto guest = vm.guest();
    // The last grant lies in the third unit; the guest holds it.
    EXPECT(guest.bind(1, grants.back().offset, grants.back().length, grants.back().key) == 0);
    for (const auto& grant : grants) memory.release(grant.offset);
    memory.reclaim();
    EXPECT(host.tableUnits == 3 && host.tableShrinks == 0);
    guest.close(1);
    memory.reclaim();
    EXPECT(host.tableUnits == 1 && host.tableShrinks == 2);
    EXPECT(memory.stats().tableUnits == 1);
    EXPECT(dsa::sharedLoad(vm.grants.data() + dsa::kGrantsSlotsAt) == 8191);
    EXPECT(host.backed == 0);
    // And it grows again when it is needed.
    for (int i = 0; i < 8192; ++i) EXPECT(memory.allocate(kGranule, 200).has_value());
    EXPECT(host.tableUnits == 2 && host.tableGrows == 3);
}

// pr7: a unit of the table the host will not commit takes that allocation down the copy path,
// as a piece it will not commit does.
static void pr7_a_table_unit_the_host_will_not_commit_takes_the_copy_path() {
    FakeVm vm(4 * kGiB);
    FakeHost host;
    host.tableLimit = 0;
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, vm, host));
    for (int i = 0; i < 8191; ++i) EXPECT(memory.allocate(kGranule, 100).has_value());
    dsa::GrantRefusal why = dsa::GrantRefusal::NotRefused;
    EXPECT(!memory.allocate(kGranule, 100, &why).has_value());
    EXPECT(why == dsa::GrantRefusal::CommitFailed);
    EXPECT(host.backed == 8191 * kGranule);
}

// pr7: a renderer that starts again takes the table's units over as they are, and lets go of
// the last ones once no grant the guest holds is in them.
static void pr7_a_restarted_renderer_takes_the_tables_units_over() {
    FakeVm vm(4 * kGiB);
    FakeHost host;
    std::vector<std::pair<uint64_t, uint64_t>> pieces;
    dsa::GraphicsGrant held{};
    {
        dsa::GraphicsMemory before;
        EXPECT(attach(before, vm, host));
        for (int i = 0; i < 8200; ++i) held = *before.allocate(kGranule, 100);
        auto guest = vm.guest();
        EXPECT(guest.bind(1, held.offset, held.length, held.key) == 0);
        EXPECT(host.tableUnits == 2);
        for (const auto& piece : host.pieces) pieces.push_back(piece);
    }
    dsa::GraphicsMemory after;
    EXPECT(attach(after, vm, host, pieces));
    // The held grant lies in the second unit, which stays; the rest went back.
    EXPECT(host.tableUnits == 2 && host.backed == kGranule);
    EXPECT(after.stats().heldBytes == kGranule && after.stats().tableUnits == 2);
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

// pr7: a host that cannot start the device gives the memory as two fixed regions, the release
// slots at the start of the data region, as the guest kernel reads them there. No grant ever
// covers them, every unit of the table is there from the start, and a grant is still backed
// (committed) before its key is written and given back after the guest lets go: host-visible
// memory is mapped, not copied.
static void pr7_a_fixed_region_never_grants_its_release_slots() {
    const uint64_t slots = 2 * dsa::kUnitSlotBytes;
    FakeVm vm(512 * kMiB);
    dsa::writeGrantsHeader(vm.grants.data(), 0x52, 512 * kMiB, slots);
    FakeHost host;
    host.tableUnits = 2;
    dsa::GraphicsMemory memory;
    // A piece a renderer before named at the slots is not taken as a grant's.
    EXPECT(attach(memory, vm, host, {{0, kGranule}}));
    uint64_t lowest = UINT64_MAX;
    uint64_t granted = 0;
    for (;;) {
        dsa::GrantRefusal why = dsa::GrantRefusal::NotRefused;
        auto grant = memory.allocate(16 * kMiB, 100, &why);
        if (!grant) {
            EXPECT(why == dsa::GrantRefusal::Full);
            break;
        }
        lowest = std::min(lowest, grant->offset);
        granted += grant->length;
        EXPECT(host.pieces.count(grant->offset) == 1);
    }
    EXPECT(lowest == slots);
    // Everything but the slots, short of one 16 MiB block, is granted without a copy.
    EXPECT(granted + 16 * kMiB > 512 * kMiB - slots);
    EXPECT(host.tableGrows == 0);
    // Release slots that are not whole granules, or the whole region, are refused.
    FakeVm odd(512 * kMiB);
    dsa::writeGrantsHeader(odd.grants.data(), 0x53, 512 * kMiB, kGranule / 2);
    FakeHost other;
    dsa::GraphicsMemory refused;
    EXPECT(!attach(refused, odd, other));
}

// pr7: with a cap of 1023 MiB, once 1023 MiB is held, a grant past the cap is refused by the
// cap, never as "no free range". The window the service made for this cap before was 1 GiB,
// which left 1 MiB of free range once the cap was reached, so a 16 MiB grant was refused as
// Full and the cap was never the reason given. In the window the service makes now (the cap's
// layout, 32 GiB) and in that 1 GiB window both, the reason is the cap.
static void pr7_a_1023_mib_cap_refuses_a_grant_past_it_for_the_cap_not_a_free_range() {
    const uint64_t cap = 1023 * kMiB;
    EXPECT(cappedWindow(cap) == 32 * kGiB);
    for (uint64_t windowLength : {cappedWindow(cap), kGiB}) {
        FakeVm vm(windowLength);
        FakeHost host;
        host.cap = cap;
        dsa::GraphicsMemory memory;
        EXPECT(attach(memory, vm, host, {}, cap));
        for (int i = 0; i < 1023; ++i) EXPECT(memory.allocate(kMiB, 100).has_value());
        EXPECT(host.backed == cap);
        dsa::GrantRefusal why = dsa::GrantRefusal::NotRefused;
        EXPECT(!memory.allocate(16 * kMiB, 100, &why).has_value());
        EXPECT(why == dsa::GrantRefusal::CapReached);
        why = dsa::GrantRefusal::NotRefused;
        EXPECT(!memory.allocate(kGranule, 100, &why).has_value());
        EXPECT(why == dsa::GrantRefusal::CapReached);
        // Larger than the cap itself: never under it, whatever the window holds.
        why = dsa::GrantRefusal::NotRefused;
        EXPECT(!memory.allocate(cap + kGranule, 100, &why).has_value());
        EXPECT(why == dsa::GrantRefusal::CapReached);
        EXPECT(host.backed == cap);
    }
}

// pr7: below the cap, a grant is never refused, nor sent down the copy path, for want of a free
// range, however grants let go of in the middle cut the window up. With a 1023 MiB cap, 1023
// grants of 1 MiB, then four of them let go of apart from each other: 4 MiB fits under the cap.
// In the 1 GiB window the service made for this cap before, the free ranges were four of 1 MiB
// and 1 MiB at the end, so the 4 MiB grant was refused as Full and copied.
static void pr7_a_window_cut_up_below_a_1023_mib_cap_still_grants_what_fits_under_it() {
    const uint64_t cap = 1023 * kMiB;
    FakeVm vm(cappedWindow(cap));
    FakeHost host;
    host.cap = cap;
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, vm, host, {}, cap));
    std::vector<dsa::GraphicsGrant> grants;
    for (int i = 0; i < 1023; ++i) {
        auto grant = memory.allocate(kMiB, 100);
        EXPECT(grant.has_value());
        if (grant) grants.push_back(*grant);
    }
    EXPECT(grants.size() == 1023);
    if (grants.size() != 1023) return;
    for (int i : {100, 300, 500, 700}) memory.release(grants[i].offset);
    dsa::GrantRefusal why = dsa::GrantRefusal::Full;
    auto four = memory.allocate(4 * kMiB, 100, &why);
    EXPECT(four.has_value() && why == dsa::GrantRefusal::NotRefused);
    EXPECT(host.backed == cap);
    // The cap is reached again, and is what refuses the next grant.
    EXPECT(!memory.allocate(kMiB, 100, &why).has_value() && why == dsa::GrantRefusal::CapReached);
}

// pr7: with the cap's layout, whatever grants of whatever sizes come and go, a grant is refused
// only when it would take what is held past the cap, and then for the cap; one that fits under
// the cap is always granted.
static void pr7_with_a_cap_only_the_cap_refuses_a_grant_however_grants_come_and_go() {
    const uint64_t cap = 16 * kMiB;
    const uint64_t capGranules = cap / kGranule;
    FakeVm vm(cappedWindow(cap));
    EXPECT(vm.length == 512 * kMiB);
    FakeHost host;
    host.cap = cap;
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, vm, host, {}, cap));
    std::mt19937_64 rng(11);
    std::vector<dsa::GraphicsGrant> live;
    int granted = 0;
    int refused = 0;
    for (int step = 0; step < 20000; ++step) {
        if (!live.empty() && rng() % 3 == 0) {
            const size_t at = static_cast<size_t>(rng() % live.size());
            memory.release(live[at].offset);
            live[at] = live.back();
            live.pop_back();
            continue;
        }
        // A size class at random, then a size in it, so grants of one granule and of the whole
        // cap, and every size between, come and go together.
        const uint64_t cls = rng() % dsa::capClassCount(capGranules);
        const uint64_t top = uint64_t(1) << cls;
        const uint64_t low = top / 2 + 1;
        const uint64_t granules = low + rng() % (top - low + 1);
        // What was let go of goes back first, as the allocation does before it looks.
        memory.reclaim();
        const bool fits = host.backed + granules * kGranule <= cap;
        dsa::GrantRefusal why = dsa::GrantRefusal::NotRefused;
        auto grant = memory.allocate(granules * kGranule, 100, &why);
        if (fits) {
            EXPECT(grant.has_value() && why == dsa::GrantRefusal::NotRefused);
        } else {
            EXPECT(!grant.has_value() && why == dsa::GrantRefusal::CapReached);
        }
        if (grant) {
            live.push_back(*grant);
            ++granted;
        } else {
            ++refused;
        }
    }
    // Both happened many times: the cap was reached often, with the window cut up.
    EXPECT(granted > 1000 && refused > 1000);
}

// A fixed data region for a cap, as the service makes it when the device cannot start: the cap
// in whole shared region units (2 MiB), starting with two units of release slots, no larger
// than the 1022 MiB those slots cover (dsa-host-core's pr7 tests check the service gives 100
// MiB for 100 and 102 MiB for 101). Its table has every unit the slots cover from the start,
// two, in a grants region of 2 MiB, and the renderer is handed the slots as the data region's
// first bytes.
struct FixedRegion {
    FakeVm vm;
    FakeHost host;
    static constexpr uint64_t kUnits = 2;
    static constexpr uint64_t kSlots = kUnits * dsa::kUnitSlotBytes;

    explicit FixedRegion(uint64_t cap) : vm(regionFor(cap)) {
        vm.grants.assign(2 * kMiB, 0);
        vm.slots.assign(kSlots, 0);
        dsa::writeGrantsHeader(vm.grants.data(), 0x54, vm.length, kSlots);
        host.tableUnits = kUnits;
    }

    static uint64_t regionFor(uint64_t cap) {
        const uint64_t unit = 2 * kMiB;
        const uint64_t most = 2 * dsa::kUnitSlots * kGranule - unit;
        return std::min((cap + unit - 1) / unit * unit, most);
    }
};

// pr7: a fixed region of any size the settings give is taken, not refused. Its table has the two
// units its release slots cover from the start, while a region under 512 MiB needs only one, and
// the renderer refused a table of more units than its window needs: with a cap under 512 MiB
// every host-visible byte went through the stream (83a9ffcde, #1264, against the check of
// 7ff50d5cd, #1236). A window's table is still held to what its window needs.
static void pr7_a_fixed_region_under_512_mib_is_taken_not_refused() {
    for (uint64_t cap : {16 * kMiB, 100 * kMiB, 101 * kMiB, 256 * kMiB, 510 * kMiB, 512 * kMiB,
                         4 * kGiB}) {
        FixedRegion region(cap);
        dsa::GraphicsMemory memory;
        EXPECT(attach(memory, region.vm, region.host, {}, cap));
        auto grant = memory.allocate(kGranule, 100);
        EXPECT(grant && grant->offset == FixedRegion::kSlots);
        EXPECT(region.host.tableGrows == 0);
    }
    // A window of 102 MiB whose table claims two units is not the service's.
    FakeVm vm(102 * kMiB);
    vm.grants.assign(2 * kMiB, 0);
    vm.slots.assign(2 * dsa::kUnitSlotBytes, 0);
    dsa::writeGrantsHeader(vm.grants.data(), 0x55, vm.length);
    FakeHost host;
    host.tableUnits = 2;
    dsa::GraphicsMemory memory;
    EXPECT(!attach(memory, vm, host));
}

// pr7: a fixed region hands out what the cap allows and refuses past it for the cap. Nobody but
// the renderer hands a fixed region out (the service backs no piece of it), so the renderer
// keeps to the cap there itself. A region of 102 MiB for a cap of 101 MiB (the cap in whole
// 2 MiB units) has 896 KiB of free range left once 101 MiB is held: a grant there took what was
// held past the cap, since the renderer was told no cap for fixed regions (83a9ffcde, #1264).
static void pr7_a_fixed_region_larger_than_its_cap_refuses_a_grant_past_it_for_the_cap() {
    const uint64_t cap = 101 * kMiB;
    FixedRegion region(cap);
    EXPECT(region.vm.length == 102 * kMiB);
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, region.vm, region.host, {}, cap));
    std::vector<dsa::GraphicsGrant> grants;
    for (int i = 0; i < 101; ++i) {
        auto grant = memory.allocate(kMiB, 100);
        EXPECT(grant.has_value());
        if (grant) grants.push_back(*grant);
    }
    EXPECT(region.host.backed == cap);
    dsa::GrantRefusal why = dsa::GrantRefusal::NotRefused;
    EXPECT(!memory.allocate(kGranule, 100, &why).has_value());
    EXPECT(why == dsa::GrantRefusal::CapReached);
    why = dsa::GrantRefusal::NotRefused;
    EXPECT(!memory.allocate(512 * 1024, 100, &why).has_value());
    EXPECT(why == dsa::GrantRefusal::CapReached);
    EXPECT(region.host.backed == cap && region.host.grows == 101);
    // What was let go of makes room under the cap again.
    if (grants.size() != 101) return;
    memory.release(grants[50].offset);
    auto again = memory.allocate(kMiB, 100, &why);
    EXPECT(again.has_value() && why == dsa::GrantRefusal::NotRefused);
    EXPECT(region.host.backed == cap);
}

// pr7: in a fixed region of exactly its cap, the release slots at its start leave 128 KiB less
// than the cap to grant. A grant past the cap is refused for the cap; one under the cap that no
// free range is long enough for is refused as Full, which it is: the region cannot hold the
// cap's layout, and the log says no free range was long enough though less than the cap is
// held. Before the renderer was told the cap here, every refusal at the region's end was Full.
static void pr7_a_fixed_region_says_the_cap_past_it_and_full_below_it() {
    const uint64_t cap = 512 * kMiB;
    FixedRegion region(cap);
    EXPECT(region.vm.length == cap);
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, region.vm, region.host, {}, cap));
    for (int i = 0; i < 511; ++i) EXPECT(memory.allocate(kMiB, 100).has_value());
    // 511 MiB held; 896 KiB of free range left at the end, past the slots' 128 KiB.
    EXPECT(region.host.backed == 511 * kMiB);
    dsa::GrantRefusal why = dsa::GrantRefusal::NotRefused;
    EXPECT(!memory.allocate(2 * kMiB, 100, &why).has_value());
    EXPECT(why == dsa::GrantRefusal::CapReached);
    why = dsa::GrantRefusal::NotRefused;
    EXPECT(!memory.allocate(kMiB, 100, &why).has_value());
    EXPECT(why == dsa::GrantRefusal::Full);
    // What fits in the free range left is granted, up to the region's end.
    for (int i = 0; i < 14; ++i) EXPECT(memory.allocate(kGranule, 100).has_value());
    EXPECT(region.host.backed == cap - FixedRegion::kSlots);
    why = dsa::GrantRefusal::NotRefused;
    EXPECT(!memory.allocate(kGranule, 100, &why).has_value());
    EXPECT(why == dsa::GrantRefusal::Full);
    why = dsa::GrantRefusal::NotRefused;
    EXPECT(!memory.allocate(3 * kGranule, 100, &why).has_value());
    EXPECT(why == dsa::GrantRefusal::CapReached);
    EXPECT(std::strstr(dsa::grantRefusalText(dsa::GrantRefusal::Full), "long enough") != nullptr);
    EXPECT(std::strstr(dsa::grantRefusalText(dsa::GrantRefusal::Full), "less than") != nullptr);
}

// pr7: with a cap past the largest fixed region (4 GiB against 1022 MiB), the region's end, not
// the cap, refuses what does not fit: a grant larger than the region is too large, and one that
// finds no free range while less than the cap is held is Full. The cap still refuses a grant
// larger than itself.
static void pr7_a_fixed_region_smaller_than_its_cap_refuses_at_its_end_as_it_is() {
    const uint64_t cap = 4 * kGiB;
    FixedRegion region(cap);
    EXPECT(region.vm.length == 1022 * kMiB);
    dsa::GraphicsMemory memory;
    EXPECT(attach(memory, region.vm, region.host, {}, cap));
    dsa::GrantRefusal why = dsa::GrantRefusal::NotRefused;
    EXPECT(!memory.allocate(2 * kGiB, 100, &why).has_value());
    EXPECT(why == dsa::GrantRefusal::TooLarge);
    why = dsa::GrantRefusal::NotRefused;
    EXPECT(!memory.allocate(cap + kGranule, 100, &why).has_value());
    EXPECT(why == dsa::GrantRefusal::CapReached);
    for (int i = 0; i < 1021; ++i) EXPECT(memory.allocate(kMiB, 100).has_value());
    why = dsa::GrantRefusal::NotRefused;
    EXPECT(!memory.allocate(kMiB, 100, &why).has_value());
    EXPECT(why == dsa::GrantRefusal::Full);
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
    pr7_the_table_holds_a_grant_of_every_granule_of_the_window();
    pr7_the_table_grows_past_16383_grants_without_the_copy_path();
    nfr2_a_table_unit_let_go_returns_its_commit_while_the_vm_runs();
    pr7_a_table_unit_the_host_will_not_commit_takes_the_copy_path();
    pr7_a_restarted_renderer_takes_the_tables_units_over();
    nfr1_a_staging_grant_larger_than_16_mib_is_not_kept();
    nfr3_a_revoke_wakes_the_trim_and_a_grant_let_go_first_needs_no_note();
    nfr3_the_guest_kernel_tells_the_renderer_when_it_lets_go_of_a_revoked_grant();
    pr7_a_fixed_region_never_grants_its_release_slots();
    pr7_a_1023_mib_cap_refuses_a_grant_past_it_for_the_cap_not_a_free_range();
    pr7_a_window_cut_up_below_a_1023_mib_cap_still_grants_what_fits_under_it();
    pr7_with_a_cap_only_the_cap_refuses_a_grant_however_grants_come_and_go();
    pr7_a_fixed_region_under_512_mib_is_taken_not_refused();
    pr7_a_fixed_region_larger_than_its_cap_refuses_a_grant_past_it_for_the_cap();
    pr7_a_fixed_region_says_the_cap_past_it_and_full_below_it();
    pr7_a_fixed_region_smaller_than_its_cap_refuses_at_its_end_as_it_is();
    if (failures) {
        std::fprintf(stderr, "%d failures\n", failures);
        return 1;
    }
    std::puts("graphics memory: all passed");
    return 0;
}
