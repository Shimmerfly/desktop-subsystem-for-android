// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The graphics memory the host shares with the guest: Vulkan host-visible memory, and the
// staging memory a gralloc buffer's CPU upload or read back goes through, without a copy
// through the stream.
//
// Without it, a Hyper-V VM has no memory the guest and the host renderer share. The guest
// driver keeps a copy of every host-visible allocation, finds what changed in it before each
// submit, sends that through the stream and reads back what the device wrote, and an app that
// uploads a lot spends a CPU on it.
//
// Three parts, which the host gives the guest (on Windows as the bars of a PCI device the
// service emulates; a host that names fixed regions puts the slots at the start of the data):
//
// - the grants table, which the guest may only read: a header, then entries of
//   kGrantEntryBytes, one for each grant out: its key, where it lies in the data window, its
//   length, its sequence number and its owner. Entry n lies at (n + 1) * kGrantEntryBytes.
// - the release slots, which the guest writes: one u64 for each entry, entry n's at
//   (n + 1) * 8 (the first u64 is unused, so an entry and its slot lie in the same unit).
//
// The table and the slots grow and shrink by units of kUnitSlots entries, as the window does
// by pieces: a unit is one piece of memory, its part of the table then its part of the slots.
// The first unit holds the header and is there for as long as the VM runs. When every entry is
// in use, the renderer asks the platform to back the next unit (`growUnit`) and writes the new
// count of entries in the header, which is how far the guest kernel reads; when none of the
// last unit's entries is in use any more, it lowers the count and drops the unit
// (`shrinkUnit`), whose pages and commit go back to the host. The table may grow to hold as
// many grants as the window holds grants of one granule, so it is never what refuses a grant
// while the window has room.
// - the data window, a range of guest addresses as large as the host's memory. Nothing backs it
//   at first. When the user set a cap, the window holds the cap's layout (capLayoutBytes):
//   a region for each class of grant sizes, in which a grant that fits under the cap always
//   finds a free slot, so the cap, never a lack of free range, is what refuses a grant.
//
// When a guest process allocates host-visible memory, the renderer takes a free range of the
// window (the first free slot of the grant's class with a cap, first fit without) and a free
// entry, asks the platform to back that range with new memory
// (`grow`: on Windows the service makes a section committed whole and maps it into the VM, and
// the renderer maps the same section at the same offset of its reservation of the window),
// imports it into Vulkan (VK_EXT_external_memory_host) and writes the entry: a random 64-bit
// key last. The key goes only to the process that allocated, on its own stream. The guest
// kernel's driver lets a file map the range only once the file has shown the key, and lets one
// file at a time hold a grant, so an app maps only its own allocations. Since the memory is
// backed before the key is written, neither the guest nor a driver ever touches a page that is
// not committed.
//
// A grant is let go of in two halves. The renderer revokes it (zeroes the key) when the guest
// frees the memory, when the process ends, or when the renderer starts again. The guest kernel
// lets go of it when the file holding it releases it or closes: it takes away every mapping of
// the range, then writes "released" in the entry's release slot. Only once it has seen that
// does the renderer drop the range's memory (`shrink`), which gives its pages and its commit
// back to the host while the VM runs, and only then may the range and the entry be granted
// again: a new grant gets new memory, which reads as zeros, so no app ever sees another's.
//
// Each half wakes the renderer's trim, which takes the grants back, and nothing else does: it
// never looks on a timer. A revoke wakes it itself (setRevokeWake), so a grant the guest let go
// of first comes back at once. A grant the guest still holds when it is revoked comes back when
// the guest lets go, and the shared memory carries no event, so the guest kernel tells the
// renderer: when it lets go of a grant whose key is already zero, it connects to the process
// pipe port, writes kReleaseNotesHello in place of a process's confirm word and kReleasedNote,
// and closes. The slot is written first and the key read after a full fence, as the renderer
// zeroes the key and then reads the slot, so either the renderer's look after its revoke sees
// "released" or the kernel sees the key gone and sends the note.
//
// The two sides meet without a lock, as two flags do (Dekker's protocol). The guest, to bind,
// finds the entry with its key, writes "bound" in the slot, then reads the key again and backs
// out if it is gone. The renderer, to revoke, zeroes the key, then reads the slot. A full fence
// sits between the write and the read on both sides, so at least one of them sees the other:
// either the renderer sees "bound" and waits for "released", or the guest sees the key gone.
//
// The layout is the guest kernel's too (dsa/kernel/patches/dsa-shared-memory.patch) and the
// service's (dsa_host_core::graphics_memory), which tests keep in step with these constants.

#pragma once

#include <atomic>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <map>
#include <mutex>
#include <optional>
#include <random>
#include <utility>
#include <vector>

namespace dsa {

// The unit the data window is handed out in. A multiple of every driver's
// minImportedHostPointerAlignment seen (4 KiB and 64 KiB) and of the guest's largest page.
inline constexpr uint64_t kGraphicsGranule = 64 * 1024;

// The grants table's header: the magic, then little-endian u64s at these offsets.
inline constexpr char kGrantsMagic[8] = {'D', 'S', 'A', 'G', 'R', 'N', 'T', '3'};
inline constexpr uint64_t kGrantsHeaderBytes = 64;
inline constexpr uint64_t kGrantsRegionIdAt = 8;
inline constexpr uint64_t kGrantsDataLengthAt = 16;
inline constexpr uint64_t kGrantsGranuleAt = 24;
// Where the window starts after the release slots, when they share its region; 0 otherwise.
inline constexpr uint64_t kGrantsAckBytesAt = 32;
// How many times a renderer has taken the table over (it counts up at each start).
inline constexpr uint64_t kGrantsGenerationAt = 40;
// The next sequence number, kept in the table so a renderer that starts again never reuses one.
inline constexpr uint64_t kGrantsNextSeqAt = 48;
// How many entries the units backed now hold: the guest reads none past it.
inline constexpr uint64_t kGrantsSlotsAt = 56;

// Each entry's fields (key, offset in the window, length in bytes, sequence number, owner: the
// guest process, for logs). An entry with a length is in use; its grant is live while its key
// is not 0.
inline constexpr uint64_t kGrantEntryBytes = 64;
inline constexpr uint64_t kGrantKeyAt = 0;
inline constexpr uint64_t kGrantOffsetAt = 8;
inline constexpr uint64_t kGrantLengthAt = 16;
inline constexpr uint64_t kGrantSeqAt = 24;
inline constexpr uint64_t kGrantOwnerAt = 32;
inline constexpr uint64_t kReleaseSlotEntryBytes = 8;

// A unit of the table: kUnitSlots rooms of the table (the first unit's first is the header),
// and as many release slots, each part whole granules.
inline constexpr uint64_t kUnitSlots = 8192;
inline constexpr uint64_t kUnitTableBytes = kUnitSlots * kGrantEntryBytes;
inline constexpr uint64_t kUnitSlotBytes = kUnitSlots * kReleaseSlotEntryBytes;
inline constexpr uint64_t kTableUnitBytes = kUnitTableBytes + kUnitSlotBytes;
static_assert(kUnitSlotBytes % kGraphicsGranule == 0, "a unit's slots are whole granules");

// Where entry `slot` and its release slot are, from the table's and the slots' starts.
inline constexpr uint64_t grantEntryAt(uint64_t slot) { return (slot + 1) * kGrantEntryBytes; }
inline constexpr uint64_t releaseSlotAt(uint64_t slot) {
    return (slot + 1) * kReleaseSlotEntryBytes;
}
// The entries `units` units hold, and the unit entry `slot` lies in.
inline constexpr uint64_t tableSlots(uint64_t units) { return units ? units * kUnitSlots - 1 : 0; }
inline constexpr uint64_t tableUnitOf(uint64_t slot) { return (slot + 1) / kUnitSlots; }
// The most units the table of a window of `windowLength` grows to: room for as many grants as
// the window holds when each is one granule.
inline constexpr uint64_t tableUnitsMax(uint64_t windowLength) {
    return windowLength / kGraphicsGranule / kUnitSlots + 1;
}

// A capped window's layout, as the service sizes the window for it
// (dsa_host_core::graphics_memory::cap_layout_bytes). Class k holds the grants of more than
// 2^(k-1) and at most 2^k granules, each at the start of a slot of 2^k granules of the class's
// region, which has room for twice the cap. A grant is more than half its slot (one granule
// fills its slot), so the slots in use cover at most twice what the class's grants hold; while
// what the window holds and a new grant of l granules stay within the cap, that is at most
// 2 * (cap - l) granules, less than the region less one slot (a slot is less than 2 * l). So a
// grant that fits under the cap always finds a free slot, however grants came and went, and a
// grant that finds none would take what the window holds past the cap.
inline constexpr uint64_t capClassOf(uint64_t granules) {
    uint64_t cls = 0;
    while ((uint64_t(1) << cls) < granules) ++cls;
    return cls;
}
inline constexpr uint64_t capClassCount(uint64_t capGranules) {
    return capGranules ? capClassOf(capGranules) + 1 : 0;
}
inline constexpr uint64_t capClassGranules(uint64_t capGranules, uint64_t cls) {
    const uint64_t slot = uint64_t(1) << cls;
    return (2 * capGranules + slot - 1) / slot * slot;
}
// The bytes the layout of a cap of `cap` bytes takes, its classes one after another.
inline constexpr uint64_t capLayoutBytes(uint64_t cap) {
    const uint64_t capGranules = cap / kGraphicsGranule;
    uint64_t total = 0;
    for (uint64_t cls = 0; cls < capClassCount(capGranules); ++cls) {
        total += capClassGranules(capGranules, cls);
    }
    return total * kGraphicsGranule;
}

// A release slot holds (seq << 2) | state, written by the guest kernel.
inline constexpr uint64_t kSlotBound = 1;
inline constexpr uint64_t kSlotReleased = 2;

inline constexpr uint64_t slotValue(uint64_t seq, uint64_t state) { return (seq << 2) | state; }

// The guest kernel's connection to the process pipe port (5567) that says it let go of grants
// the renderer had revoked: kReleaseNotesHello where a guest process writes its confirm word
// (100), then kReleasedNote, then it closes (a kernel that let go of more while its note waited
// to go sends one note for all). The renderer answers nothing on it; each note wakes the trim,
// which reads the release slots.
inline constexpr int32_t kReleaseNotesHello = 101;
inline constexpr uint32_t kReleasedNote = 0x31525344;  // "DSR1"

// Plain loads and stores of the shared memory, which the other side changes under us. Aligned
// 8-byte accesses are single accesses on x86-64 and arm64.
inline uint64_t sharedLoad(const uint8_t* at) {
    return *reinterpret_cast<const volatile uint64_t*>(at);
}
inline void sharedStore(uint8_t* at, uint64_t value) {
    *reinterpret_cast<volatile uint64_t*>(at) = value;
}

// Writes the grants table's header for a new window (the service does, when it makes the
// table). The entries must be zero.
inline void writeGrantsHeader(uint8_t* grants, uint64_t regionId, uint64_t windowLength,
                              uint64_t ackBytes = 0) {
    std::memcpy(grants, kGrantsMagic, sizeof(kGrantsMagic));
    sharedStore(grants + kGrantsRegionIdAt, regionId);
    sharedStore(grants + kGrantsDataLengthAt, windowLength);
    sharedStore(grants + kGrantsGranuleAt, kGraphicsGranule);
    sharedStore(grants + kGrantsAckBytesAt, ackBytes);
    sharedStore(grants + kGrantsGenerationAt, 0);
    sharedStore(grants + kGrantsNextSeqAt, 1);
    sharedStore(grants + kGrantsSlotsAt, tableSlots(1));
}

// A grant: where it starts in the data window, how long it is, and its key.
struct GraphicsGrant {
    uint64_t offset = 0;
    uint64_t length = 0;
    uint64_t key = 0;
    // Which attach of the window it is from: a grant of a window taken over again (the next
    // boot) is no longer the allocator's to revoke.
    uint64_t generation = 0;
};

// Why an allocation did not get a grant, for the renderer's one log line each.
enum class GrantRefusal {
    NotRefused,
    NoRegion,      // the renderer has no window (the service made none, or it is off)
    TooLarge,      // larger than the window
    Full,          // under any cap, no free range of the window is long enough, or every entry
                   // is in use
    CommitFailed,  // the host would not commit the memory (its commit limit is reached)
    CapReached,    // the cap the user's settings set is reached
    GrowFailed,    // the platform could not back the memory for another reason
};

inline const char* grantRefusalText(GrantRefusal why) {
    switch (why) {
        case GrantRefusal::NotRefused:
            return "none";
        case GrantRefusal::NoRegion:
            return "there is no graphics memory shared with the guest";
        case GrantRefusal::TooLarge:
            return "the allocation is larger than the memory shared with the guest can be";
        case GrantRefusal::Full:
            return "the memory shared with the guest has no free range long enough for it, or no "
                   "entry left, though it holds less than any cap set in the settings";
        case GrantRefusal::CommitFailed:
            return "the host would not commit more memory to share with the guest (its commit "
                   "limit is reached)";
        case GrantRefusal::CapReached:
            return "the memory shared with the guest has reached the cap set in the settings";
        case GrantRefusal::GrowFailed:
            return "the host could not back more of the memory shared with the guest";
    }
    return "unknown";
}

// What the platform's grow answers.
inline constexpr int kGrowDone = 0;
inline constexpr int kGrowCapReached = 1;
inline constexpr int kGrowCommitRefused = 2;
inline constexpr int kGrowFailed = 3;

// The renderer's side: hands out the data window, backs and drops its pieces, and keeps the
// grants table, which it grows and shrinks by units.
//
// Thread safe. `grow` and `shrink` are called with no lock held: `grow(context, offset,
// length)` backs `length` bytes at `offset` of the window with new memory that reads as zeros,
// mapped at `window + offset` here, and answers kGrowDone or why not; `shrink(context, offset,
// tell)` drops the piece at `offset` (its pages and commit go back), and with `tell` 0 only
// unmaps it here (the VM it was backed for has gone). `growUnit(context, unit)` and
// `shrinkUnit(context, unit, tell)` do the same for a unit of the table, mapped at
// `grants + unit * kUnitTableBytes` and `slots + unit * kUnitSlotBytes`.
class GraphicsMemory {
   public:
    using Grow = int (*)(void* context, uint64_t offset, uint64_t length);
    using Shrink = void (*)(void* context, uint64_t offset, int tell);
    using GrowTable = int (*)(void* context, uint64_t unit);
    using ShrinkTable = void (*)(void* context, uint64_t unit, int tell);

    struct Stats {
        uint64_t regionBytes = 0;
        uint64_t grantedBytes = 0;
        // Revoked by the renderer, still held by the guest.
        uint64_t heldBytes = 0;
        // Backed now: what is granted or held, and nothing more.
        uint64_t committedBytes = 0;
        uint32_t grants = 0;
        // Units of the table backed now, the first among them.
        uint32_t tableUnits = 0;
    };

    // Takes over the window: this process's reservations of the grants table (`grants`,
    // `grantsLength` bytes) and the release slots (`slots`, `slotsLength`), of which the first
    // `tableUnits` units are backed and mapped, and of the window (`window`, `windowLength`
    // bytes). `cap` is the cap the user's settings set on what the window holds, in bytes, or
    // 0 for none: a grant that would take what is held past it is refused for the cap, in a
    // window and in a fixed region alike, and a window that holds the cap's layout
    // (capLayoutBytes) is handed out by it.
    // `pieces` offsets and lengths are the pieces the platform backs now, from a
    // renderer before this one. Every grant that renderer wrote is revoked; the pieces the
    // guest no longer holds are dropped at once, and the others once it lets them go, and so
    // are the table's last units none of whose entries the guest holds. A window taken over
    // before is let go of first: its pieces and units are unmapped here only. False, with
    // nothing taken, when the table is not the service's (its magic, window or granule differ)
    // or the reservations are too short for the table to grow; `failure`, when given, then says
    // which.
    bool attach(uint8_t* grants, uint64_t grantsLength, uint8_t* slots, uint64_t slotsLength,
                uint64_t tableUnits, uint8_t* window, uint64_t windowLength, uint64_t cap,
                const uint64_t* pieceOffsets, const uint64_t* pieceLengths, uint32_t pieces,
                Grow grow, Shrink shrink, GrowTable growUnit, ShrinkTable shrinkUnit,
                void* context, const char** failure = nullptr) {
        if (failure) *failure = "the memory the service shares is not a grants table this "
                                "renderer knows";
        if (!grants || !slots || !window || windowLength == 0 ||
            windowLength % kGraphicsGranule != 0 || tableUnits == 0 ||
            grantsLength < kGrantsHeaderBytes ||
            std::memcmp(grants, kGrantsMagic, sizeof(kGrantsMagic)) != 0 ||
            sharedLoad(grants + kGrantsDataLengthAt) != windowLength ||
            sharedLoad(grants + kGrantsGranuleAt) != kGraphicsGranule) {
            return false;
        }
        // A host that names fixed regions puts the release slots at the start of the data
        // region: whole granules there, which are never granted. Its table has every unit those
        // slots cover from the start, which is more than a region under 512 MiB needs (one), so
        // there the table is as many units as it is handed; a window's table may grow only to
        // what the window needs.
        const uint64_t ackBytes = sharedLoad(grants + kGrantsAckBytesAt);
        const uint64_t windowUnits = tableUnitsMax(windowLength);
        const uint64_t maxUnits = ackBytes && tableUnits > windowUnits ? tableUnits : windowUnits;
        if (tableUnits > maxUnits || grantsLength < maxUnits * kUnitTableBytes ||
            slotsLength < maxUnits * kUnitSlotBytes) {
            return false;
        }
        if (ackBytes % kGraphicsGranule != 0 || ackBytes >= windowLength) return false;
        detach();
        std::vector<std::pair<uint64_t, uint64_t>> drops;
        {
            std::lock_guard<std::mutex> lock(mMutex);
            mGrants = grants;
            mSlots = slots;
            mWindow = window;
            mWindowLength = windowLength;
            mCap = cap;
            layOutLocked(ackBytes);
            mMaxUnits = maxUnits;
            mGrow = grow;
            mShrink = shrink;
            mGrowTable = growUnit;
            mShrinkTable = shrinkUnit;
            mContext = context;
            ++mGeneration;
            sharedStore(grants + kGrantsGenerationAt,
                        sharedLoad(grants + kGrantsGenerationAt) + 1);
            takeOverLocked(tableUnits, pieceOffsets, pieceLengths, pieces, &drops);
        }
        runDrops(drops, 1);
        shrinkTable();
        return true;
    }

    // Lets go of the window: nothing is handed out any more, and every piece still mapped here
    // is unmapped here only (the VM it was backed for has gone, or another renderer takes
    // over). What the guest maps stays its own until it lets go of it.
    void detach() {
        std::lock_guard<std::mutex> table(mTableMutex);
        std::vector<std::pair<uint64_t, uint64_t>> drops;
        Shrink shrink;
        ShrinkTable shrinkUnit;
        void* context;
        uint64_t units;
        {
            std::lock_guard<std::mutex> lock(mMutex);
            for (const auto& entry : mGrantsByOffset) {
                if (entry.second.mapped) drops.emplace_back(entry.first, entry.second.length);
            }
            shrink = mShrink;
            shrinkUnit = mShrinkTable;
            context = mContext;
            units = mUnits;
            mGrants = nullptr;
            mSlots = nullptr;
            mWindow = nullptr;
            mWindowLength = 0;
            mCap = 0;
            mClassStart.clear();
            mTaken = 0;
            mGrantsByOffset.clear();
            mFree.clear();
            mFreeBits.clear();
            mUnitUsed.clear();
            mFreeCount = 0;
            mUnits = 0;
            mMaxUnits = 0;
            mGrow = nullptr;
            mShrink = nullptr;
            mGrowTable = nullptr;
            mShrinkTable = nullptr;
            mContext = nullptr;
        }
        for (const auto& drop : drops) {
            if (shrink) shrink(context, drop.first, 0);
        }
        for (uint64_t unit = units; unit-- > 1;) {
            if (shrinkUnit) shrinkUnit(context, unit, 0);
        }
    }

    bool attached() const {
        std::lock_guard<std::mutex> lock(mMutex);
        return mWindow != nullptr;
    }

    // The window's id, from the table's header, which the guest compares with the one it maps.
    uint64_t regionId() const {
        std::lock_guard<std::mutex> lock(mMutex);
        return mGrants ? sharedLoad(mGrants + kGrantsRegionIdAt) : 0;
    }

    uint64_t length() const {
        std::lock_guard<std::mutex> lock(mMutex);
        return mWindowLength;
    }

    // A grant of at least `size` bytes, in whole granules, for the guest process `owner`, with
    // new memory behind it. Grants the guest has let go of since are taken back first, so their
    // memory goes back before more is asked for.
    std::optional<GraphicsGrant> allocate(uint64_t size, uint64_t owner,
                                          GrantRefusal* why = nullptr) {
        reclaim();
        GrantRefusal refusal = GrantRefusal::NotRefused;
        const uint64_t length =
            (size == 0 ? 1 : (size + kGraphicsGranule - 1) / kGraphicsGranule) *
            kGraphicsGranule;
        uint64_t offset = 0;
        uint32_t slot = 0;
        Grow grow = nullptr;
        void* context = nullptr;
        uint64_t generation = 0;
        for (;;) {
            uint64_t unit = 0;
            {
                std::lock_guard<std::mutex> lock(mMutex);
                if (!mWindow) {
                    refusal = GrantRefusal::NoRegion;
                } else if (mCap && (length > mCap || mTaken > mCap - length)) {
                    // It would take what the window holds past the cap: refused for the cap,
                    // wherever a free range lies. A fixed region has no service that checks the
                    // cap, and may be larger than it (it is made in whole shared region units),
                    // so this is what keeps it there.
                    refusal = GrantRefusal::CapReached;
                } else if (size > mWindowLength || length > mWindowLength) {
                    refusal = GrantRefusal::TooLarge;
                } else if (mFreeCount == 0) {
                    // Every entry is in use: the table grows by a unit, then this tries again.
                    unit = mUnits;
                } else if (!takeRangeLocked(length, &offset)) {
                    // Under the cap. With the cap's layout a grant under the cap always finds a
                    // range, so this is a window or a fixed region too small for the layout,
                    // whose free ranges are all shorter than the grant: said as it is.
                    refusal = GrantRefusal::Full;
                } else {
                    slot = takeSlotLocked();
                }
                grow = mGrow;
                context = mContext;
                generation = mGeneration;
            }
            if (refusal != GrantRefusal::NotRefused || unit == 0) break;
            refusal = growTable(unit);
            if (refusal != GrantRefusal::NotRefused) break;
        }
        if (refusal == GrantRefusal::NotRefused) {
            // No lock is held while the platform backs the memory: on Windows that is a call to
            // the service.
            const int grown = grow ? grow(context, offset, length) : kGrowDone;
            if (grown != kGrowDone) {
                refusal = grown == kGrowCapReached       ? GrantRefusal::CapReached
                          : grown == kGrowCommitRefused ? GrantRefusal::CommitFailed
                                                         : GrantRefusal::GrowFailed;
            }
            std::lock_guard<std::mutex> lock(mMutex);
            if (generation != mGeneration) {
                // The window was taken over meanwhile: the range is not this window's.
                refusal = GrantRefusal::NoRegion;
            } else if (refusal != GrantRefusal::NotRefused) {
                giveRangeLocked(offset, length, true);
                freeSlotLocked(slot);
            } else {
                return finishLocked(slot, offset, length, owner, why);
            }
        }
        if (why) *why = refusal;
        return std::nullopt;
    }

    // Revokes the grant at `offset`. Its memory goes back at the next reclaim once the guest
    // does not hold it: at once when it never bound the grant or has let go of it already.
    // A `generation` other than 0 names the attach the grant came from; a grant of an earlier
    // one is left alone, since its offset may be another grant's now.
    void release(uint64_t offset, uint64_t generation = 0) {
        bool revoked = false;
        {
            std::lock_guard<std::mutex> lock(mMutex);
            if (generation != 0 && generation != mGeneration) return;
            revoked = revokeLocked(offset);
        }
        if (revoked) wakeAfterRevoke();
    }

    // Revokes every grant of the guest process `owner`, which has ended.
    void releaseOwner(uint64_t owner) {
        bool revoked = false;
        {
            std::lock_guard<std::mutex> lock(mMutex);
            std::vector<uint64_t> offsets;
            for (const auto& entry : mGrantsByOffset) {
                if (entry.second.owner == owner && entry.second.live) offsets.push_back(entry.first);
            }
            for (uint64_t offset : offsets) revoked |= revokeLocked(offset);
        }
        if (revoked) wakeAfterRevoke();
    }

    // Called with no lock held each time release() or releaseOwner() revoked something, so
    // whoever takes grants back (the renderer's trim) looks: a grant the guest let go of before
    // the revoke comes back then. One the guest still holds comes back on the guest kernel's
    // note (kReleasedNote). Null calls nothing.
    using RevokeWake = void (*)();
    void setRevokeWake(RevokeWake wake) { mRevokeWake.store(wake); }

    // Takes back the grants the guest has let go of since they were revoked, and drops their
    // memory. Returns the bytes given back.
    uint64_t reclaim() {
        std::vector<std::pair<uint64_t, uint64_t>> drops;
        {
            std::lock_guard<std::mutex> lock(mMutex);
            if (!mWindow) return 0;
            for (auto it = mGrantsByOffset.begin(); it != mGrantsByOffset.end();) {
                const Grant& grant = it->second;
                if (!grant.live && !guestHoldsLocked(grant.slot, grant.seq)) {
                    clearEntryLocked(grant.slot);
                    freeSlotLocked(grant.slot);
                    drops.emplace_back(it->first, grant.length);
                    it = mGrantsByOffset.erase(it);
                    continue;
                }
                ++it;
            }
        }
        uint64_t bytes = 0;
        for (const auto& drop : drops) bytes += drop.second;
        runDrops(drops, 1);
        if (!drops.empty()) shrinkTable();
        return bytes;
    }

    // The renderer's pointer to `offset` of the window, or null outside it.
    uint8_t* pointer(uint64_t offset) const {
        std::lock_guard<std::mutex> lock(mMutex);
        return mWindow && offset < mWindowLength ? mWindow + offset : nullptr;
    }

    // Where `pointer` is in the window, if it is in it.
    std::optional<uint64_t> offsetOf(const void* pointer) const {
        std::lock_guard<std::mutex> lock(mMutex);
        const uint8_t* at = static_cast<const uint8_t*>(pointer);
        if (!mWindow || at < mWindow || at >= mWindow + mWindowLength) return std::nullopt;
        return static_cast<uint64_t>(at - mWindow);
    }

    // Whether `size` bytes from `pointer` lie inside one live grant of `owner`: what a staging
    // copy the guest names may touch.
    bool owns(const void* pointer, uint64_t size, uint64_t owner) const {
        std::lock_guard<std::mutex> lock(mMutex);
        const uint8_t* at = static_cast<const uint8_t*>(pointer);
        if (!mWindow || at < mWindow || at >= mWindow + mWindowLength) return false;
        const uint64_t offset = static_cast<uint64_t>(at - mWindow);
        auto it = mGrantsByOffset.upper_bound(offset);
        if (it == mGrantsByOffset.begin()) return false;
        --it;
        const Grant& grant = it->second;
        if (!grant.live || grant.owner != owner) return false;
        const uint64_t end = it->first + grant.length;
        return offset < end && size <= end - offset;
    }

    Stats stats() const {
        std::lock_guard<std::mutex> lock(mMutex);
        Stats stats;
        stats.regionBytes = mWindowLength;
        for (const auto& entry : mGrantsByOffset) {
            const Grant& grant = entry.second;
            if (grant.live) {
                stats.grantedBytes += grant.length;
                stats.grants++;
            } else {
                stats.heldBytes += grant.length;
            }
        }
        stats.committedBytes = stats.grantedBytes + stats.heldBytes;
        stats.tableUnits = static_cast<uint32_t>(mUnits);
        return stats;
    }

    // For tests only: keys from a seeded generator, so a test can repeat them.
    void seedKeys(uint64_t seed) {
        std::lock_guard<std::mutex> lock(mMutex);
        mRandom.seed(seed);
        mSeeded = true;
    }

   private:
    struct Grant {
        uint32_t slot = 0;
        uint64_t length = 0;
        uint64_t seq = 0;
        uint64_t owner = 0;
        // False once revoked: the memory waits for the guest to let go of it.
        bool live = true;
        // Mapped in this process (granted by this renderer); a grant taken over from a renderer
        // before is backed in the VM but not mapped here.
        bool mapped = true;
    };

    uint8_t* entry(uint64_t slot) const { return mGrants + grantEntryAt(slot); }

    // The first entry of `unit` and the one past its last.
    static uint64_t unitFirstSlot(uint64_t unit) { return unit ? unit * kUnitSlots - 1 : 0; }
    static uint64_t unitEndSlot(uint64_t unit) { return tableSlots(unit + 1); }

    // Marks every entry of `unit`, just backed, free, and counts it in the header.
    void addUnitLocked(uint64_t unit) {
        const uint64_t end = unitEndSlot(unit);
        if (mFreeBits.size() < (end + 63) / 64) mFreeBits.resize((end + 63) / 64, 0);
        if (mUnitUsed.size() < unit + 1) mUnitUsed.resize(unit + 1, 0);
        for (uint64_t slot = unitFirstSlot(unit); slot < end; ++slot) {
            mFreeBits[slot / 64] |= uint64_t(1) << (slot % 64);
        }
        mFreeCount += end - unitFirstSlot(unit);
        mUnits = unit + 1;
        sharedStore(mGrants + kGrantsSlotsAt, tableSlots(mUnits));
    }

    // Takes the lowest free entry, so the last units empty first and go back. One is free.
    uint32_t takeSlotLocked() {
        for (size_t word = 0; word < mFreeBits.size(); ++word) {
            const uint64_t bits = mFreeBits[word];
            if (!bits) continue;
            uint64_t bit = 0;
            while (!(bits & (uint64_t(1) << bit))) ++bit;
            const uint64_t slot = word * 64 + bit;
            mFreeBits[word] &= ~(uint64_t(1) << bit);
            --mFreeCount;
            ++mUnitUsed[tableUnitOf(slot)];
            return static_cast<uint32_t>(slot);
        }
        return 0;
    }

    void freeSlotLocked(uint32_t slot) {
        mFreeBits[slot / 64] |= uint64_t(1) << (slot % 64);
        ++mFreeCount;
        --mUnitUsed[tableUnitOf(slot)];
    }

    // Backs the unit `unit` of the table, when it is still the next and no entry has come free
    // meanwhile. Called with no lock held; one thread grows or shrinks the table at a time.
    GrantRefusal growTable(uint64_t unit) {
        std::lock_guard<std::mutex> table(mTableMutex);
        GrowTable grow;
        void* context;
        uint64_t generation;
        {
            std::lock_guard<std::mutex> lock(mMutex);
            if (!mWindow) return GrantRefusal::NoRegion;
            if (mUnits != unit || mFreeCount) return GrantRefusal::NotRefused;
            // Cannot happen while the window has room: the table may hold a grant of one
            // granule for each granule of the window.
            if (unit >= mMaxUnits) return GrantRefusal::Full;
            grow = mGrowTable;
            context = mContext;
            generation = mGeneration;
        }
        // No lock of the allocator is held while the platform backs it: on Windows that is a
        // call to the service.
        const int grown = grow ? grow(context, unit) : kGrowDone;
        std::lock_guard<std::mutex> lock(mMutex);
        if (generation != mGeneration) return GrantRefusal::NoRegion;
        if (grown != kGrowDone) {
            return grown == kGrowCommitRefused ? GrantRefusal::CommitFailed
                                               : GrantRefusal::GrowFailed;
        }
        addUnitLocked(unit);
        return GrantRefusal::NotRefused;
    }

    // Drops the last units of the table while none of their entries is in use: the count in
    // the header is lowered first, so the guest reads none of them, and every entry of theirs
    // is clear already.
    void shrinkTable() {
        std::lock_guard<std::mutex> table(mTableMutex);
        std::vector<uint64_t> units;
        ShrinkTable shrink;
        void* context;
        {
            std::lock_guard<std::mutex> lock(mMutex);
            if (!mWindow) return;
            while (mUnits > 1 && mUnitUsed[mUnits - 1] == 0) {
                const uint64_t unit = mUnits - 1;
                for (uint64_t slot = unitFirstSlot(unit); slot < unitEndSlot(unit); ++slot) {
                    mFreeBits[slot / 64] &= ~(uint64_t(1) << (slot % 64));
                }
                mFreeCount -= unitEndSlot(unit) - unitFirstSlot(unit);
                mUnits = unit;
                units.push_back(unit);
            }
            if (units.empty()) return;
            mUnitUsed.resize(mUnits);
            mFreeBits.resize((tableSlots(mUnits) + 63) / 64);
            sharedStore(mGrants + kGrantsSlotsAt, tableSlots(mUnits));
            std::atomic_thread_fence(std::memory_order_seq_cst);
            shrink = mShrinkTable;
            context = mContext;
        }
        for (uint64_t unit : units) {
            if (shrink) shrink(context, unit, 1);
        }
    }

    // From the system's random source: an app sees the keys of its own grants, and a
    // generator whose state those reveal would let it work out another app's.
    uint64_t nextKeyLocked() {
        uint64_t key = 0;
        while (key == 0) {
            if (mSeeded) {
                key = mRandom();
            } else {
                std::random_device device;
                key = (static_cast<uint64_t>(device()) << 32) ^ device();
            }
        }
        return key;
    }

    uint64_t nextSeqLocked() {
        uint64_t seq = sharedLoad(mGrants + kGrantsNextSeqAt);
        if (seq == 0) seq = 1;
        sharedStore(mGrants + kGrantsNextSeqAt, seq + 1);
        return seq;
    }

    // Whether the guest kernel shows grant `seq` of entry `slot` as bound and not yet released.
    bool guestHoldsLocked(uint32_t slot, uint64_t seq) const {
        return sharedLoad(mSlots + releaseSlotAt(slot)) == slotValue(seq, kSlotBound);
    }

    void clearEntryLocked(uint32_t slot) {
        uint8_t* at = entry(slot);
        sharedStore(at + kGrantKeyAt, 0);
        std::atomic_thread_fence(std::memory_order_release);
        sharedStore(at + kGrantLengthAt, 0);
        sharedStore(at + kGrantOffsetAt, 0);
        sharedStore(at + kGrantSeqAt, 0);
        sharedStore(at + kGrantOwnerAt, 0);
    }

    // Lays the window out for the cap (capLayoutBytes) from `start`, where the granted part of
    // the window begins, when the window holds the layout: mClassStart then has each class's
    // start and, last, the layout's end. Without a cap, or in a window too small for the layout
    // (one the service made before it laid capped windows out), it stays empty and the window
    // is handed out first fit.
    void layOutLocked(uint64_t start) {
        mClassStart.clear();
        const uint64_t capGranules = mCap / kGraphicsGranule;
        // In granules, so no sum overflows: the cap is less than the window, so each class is
        // less than four times the window and there are fewer than 64 classes.
        const uint64_t windowGranules = mWindowLength / kGraphicsGranule;
        if (capGranules == 0 || capGranules >= windowGranules) return;
        uint64_t at = start / kGraphicsGranule;
        std::vector<uint64_t> starts;
        for (uint64_t cls = 0; cls < capClassCount(capGranules); ++cls) {
            starts.push_back(at * kGraphicsGranule);
            at += capClassGranules(capGranules, cls);
            if (at > windowGranules) return;
        }
        starts.push_back(at * kGraphicsGranule);
        mClassStart = std::move(starts);
    }

    // Takes [at, at + length) out of the free range `it`, which holds it.
    void cutLocked(std::map<uint64_t, uint64_t>::iterator it, uint64_t at, uint64_t length) {
        const uint64_t start = it->first;
        const uint64_t end = start + it->second;
        mFree.erase(it);
        if (at > start) mFree.emplace(start, at - start);
        if (at + length < end) mFree.emplace(at + length, end - at - length);
        mTaken += length;
    }

    // Takes `length` bytes of the window: with the cap's layout, at the start of the first free
    // slot of its class; without, first fit. False when there is no such range.
    bool takeRangeLocked(uint64_t length, uint64_t* offset) {
        *offset = 0;
        if (mClassStart.empty()) {
            for (auto it = mFree.begin(); it != mFree.end(); ++it) {
                if (it->second < length) continue;
                *offset = it->first;
                cutLocked(it, it->first, length);
                return true;
            }
            return false;
        }
        const uint64_t granules = length / kGraphicsGranule;
        const uint64_t cls = capClassOf(granules);
        if (cls + 1 >= mClassStart.size()) return false;
        const uint64_t slot = (uint64_t(1) << cls) * kGraphicsGranule;
        const uint64_t start = mClassStart[cls];
        const uint64_t end = mClassStart[cls + 1];
        // A free range that starts before the class may reach into it.
        auto it = mFree.upper_bound(start);
        if (it != mFree.begin()) --it;
        for (; it != mFree.end() && it->first < end; ++it) {
            const uint64_t from = it->first > start ? it->first : start;
            const uint64_t to = it->first + it->second < end ? it->first + it->second : end;
            const uint64_t at = start + (from - start + slot - 1) / slot * slot;
            if (at >= to || to - at < slot) continue;
            *offset = at;
            cutLocked(it, at, length);
            return true;
        }
        return false;
    }

    // Gives `length` bytes at `offset` back to the free ranges, joined with its neighbours.
    // `taken` false when it was never taken (nothing to give back).
    void giveRangeLocked(uint64_t offset, uint64_t length, bool taken) {
        if (!taken || length == 0) return;
        mTaken -= length;
        uint64_t start = offset;
        uint64_t end = offset + length;
        auto after = mFree.find(end);
        if (after != mFree.end()) {
            end += after->second;
            mFree.erase(after);
        }
        auto before = mFree.lower_bound(offset);
        if (before != mFree.begin()) {
            --before;
            if (before->first + before->second == offset) {
                start = before->first;
                mFree.erase(before);
            }
        }
        mFree.emplace(start, end - start);
    }

    std::optional<GraphicsGrant> finishLocked(uint32_t slot, uint64_t offset, uint64_t length,
                                              uint64_t owner, GrantRefusal* why) {
        Grant grant;
        grant.slot = slot;
        grant.length = length;
        grant.seq = nextSeqLocked();
        grant.owner = owner;
        mGrantsByOffset.emplace(offset, grant);
        const uint64_t key = nextKeyLocked();
        uint8_t* at = entry(slot);
        // The key goes last: an entry with a key is whole, and its memory is backed already.
        sharedStore(at + kGrantOffsetAt, offset);
        sharedStore(at + kGrantLengthAt, length);
        sharedStore(at + kGrantSeqAt, grant.seq);
        sharedStore(at + kGrantOwnerAt, owner);
        std::atomic_thread_fence(std::memory_order_release);
        sharedStore(at + kGrantKeyAt, key);
        std::atomic_thread_fence(std::memory_order_seq_cst);
        if (why) *why = GrantRefusal::NotRefused;
        return GraphicsGrant{offset, length, key, mGeneration};
    }

    // The grants a renderer before this one made in the `units` units of the table: each
    // revoked now; the memory the guest no longer holds is dropped (into `drops`), and the rest
    // waits for the guest.
    void takeOverLocked(uint64_t units, const uint64_t* pieceOffsets,
                        const uint64_t* pieceLengths, uint32_t pieces,
                        std::vector<std::pair<uint64_t, uint64_t>>* drops) {
        mGrantsByOffset.clear();
        mFree.clear();
        mTaken = 0;
        mFreeBits.clear();
        mUnitUsed.clear();
        mFreeCount = 0;
        mUnits = 0;
        for (uint64_t unit = 0; unit < units; ++unit) addUnitLocked(unit);
        // The release slots a fixed data region starts with are never granted.
        const uint64_t ackBytes = sharedLoad(mGrants + kGrantsAckBytesAt);
        mFree.emplace(ackBytes, mWindowLength - ackBytes);
        std::map<uint64_t, uint64_t> backed;
        for (uint32_t i = 0; pieceOffsets && pieceLengths && i < pieces; ++i) {
            backed.emplace(pieceOffsets[i], pieceLengths[i]);
        }
        for (uint32_t slot = static_cast<uint32_t>(tableSlots(units)); slot-- > 0;) {
            uint8_t* at = entry(slot);
            const uint64_t length = sharedLoad(at + kGrantLengthAt);
            if (length == 0) continue;
            sharedStore(at + kGrantKeyAt, 0);
            std::atomic_thread_fence(std::memory_order_seq_cst);
            const uint64_t offset = sharedLoad(at + kGrantOffsetAt);
            const uint64_t seq = sharedLoad(at + kGrantSeqAt);
            auto piece = backed.find(offset);
            const bool fits = offset % kGraphicsGranule == 0 && length % kGraphicsGranule == 0 &&
                              offset >= ackBytes && offset < mWindowLength &&
                              length <= mWindowLength - offset;
            if (fits && piece != backed.end() && piece->second == length &&
                guestHoldsLocked(slot, seq)) {
                // Held by the guest: backed until it lets go, and not mapped here.
                carveLocked(offset, length);
                Grant grant;
                grant.slot = slot;
                grant.length = length;
                grant.seq = seq;
                grant.owner = sharedLoad(at + kGrantOwnerAt);
                grant.live = false;
                grant.mapped = false;
                mGrantsByOffset.emplace(offset, grant);
                mFreeBits[slot / 64] &= ~(uint64_t(1) << (slot % 64));
                --mFreeCount;
                ++mUnitUsed[tableUnitOf(slot)];
                backed.erase(piece);
                continue;
            }
            clearEntryLocked(slot);
        }
        // Every piece no grant the guest holds covers goes back; its range is granted again only
        // once it has (runDrops).
        for (const auto& piece : backed) {
            if (piece.first % kGraphicsGranule != 0 || piece.second % kGraphicsGranule != 0 ||
                piece.first < ackBytes || piece.first >= mWindowLength ||
                piece.second > mWindowLength - piece.first) {
                continue;
            }
            carveLocked(piece.first, piece.second);
            drops->emplace_back(piece.first, piece.second);
        }
    }

    // Takes exactly [offset, offset + length) out of the free ranges.
    void carveLocked(uint64_t offset, uint64_t length) {
        auto it = mFree.upper_bound(offset);
        if (it == mFree.begin()) return;
        --it;
        const uint64_t start = it->first;
        const uint64_t end = start + it->second;
        if (offset + length > end) return;
        cutLocked(it, offset, length);
    }

    // True when it revoked a live grant.
    bool revokeLocked(uint64_t offset) {
        if (!mWindow) return false;
        auto it = mGrantsByOffset.find(offset);
        if (it == mGrantsByOffset.end() || !it->second.live) return false;
        sharedStore(entry(it->second.slot) + kGrantKeyAt, 0);
        // Between zeroing the key and any later read of the slot: the guest's bind writes the
        // slot, then reads the key, so one of the two sees the other. Its let-go mirrors it: it
        // writes "released", then reads the key, and tells the renderer when the key is gone.
        std::atomic_thread_fence(std::memory_order_seq_cst);
        // Taken back by the next reclaim (the trim, which the caller of this wakes, the guest
        // kernel's note, or the next allocation), not here: the caller may hold the decoder's
        // lock, and dropping the memory asks the platform.
        it->second.live = false;
        return true;
    }

    void wakeAfterRevoke() {
        if (RevokeWake wake = mRevokeWake.load()) wake();
    }

    // Drops the memory of each range in `drops` (with no lock held), and only then lets the
    // range be granted again: a new grant gets new memory, never the old.
    void runDrops(const std::vector<std::pair<uint64_t, uint64_t>>& drops, int tell) {
        if (drops.empty()) return;
        Shrink shrink;
        void* context;
        uint64_t generation;
        {
            std::lock_guard<std::mutex> lock(mMutex);
            shrink = mShrink;
            context = mContext;
            generation = mGeneration;
        }
        for (const auto& drop : drops) {
            if (shrink) shrink(context, drop.first, tell);
        }
        std::lock_guard<std::mutex> lock(mMutex);
        if (generation != mGeneration) return;
        for (const auto& drop : drops) giveRangeLocked(drop.first, drop.second, true);
    }

    mutable std::mutex mMutex;
    // Held while the table grows or shrinks, and never taken inside mMutex, so a unit is backed
    // or dropped once, and never both at a time.
    std::mutex mTableMutex;
    uint8_t* mGrants = nullptr;
    uint8_t* mSlots = nullptr;
    uint8_t* mWindow = nullptr;
    uint64_t mWindowLength = 0;
    // The cap on what the window holds, in bytes (0 for none); the start of each class of its
    // layout and the layout's end, empty when the window is handed out first fit; and the bytes
    // of the window taken now: granted, held by the guest, being backed or being dropped.
    uint64_t mCap = 0;
    std::vector<uint64_t> mClassStart;
    uint64_t mTaken = 0;
    Grow mGrow = nullptr;
    Shrink mShrink = nullptr;
    GrowTable mGrowTable = nullptr;
    ShrinkTable mShrinkTable = nullptr;
    void* mContext = nullptr;
    // The grants out or held, by offset in the window.
    std::map<uint64_t, Grant> mGrantsByOffset;
    // The free ranges of the window, by offset: their lengths.
    std::map<uint64_t, uint64_t> mFree;
    // The table's units backed now and the most it may grow to; a bit for each of their
    // entries, set while it is free; and how many entries of each unit are in use.
    uint64_t mUnits = 0;
    uint64_t mMaxUnits = 0;
    std::vector<uint64_t> mFreeBits;
    uint64_t mFreeCount = 0;
    std::vector<uint32_t> mUnitUsed;
    std::mt19937_64 mRandom;
    bool mSeeded = false;
    uint64_t mGeneration = 0;
    std::atomic<RevokeWake> mRevokeWake{nullptr};
};

// The renderer's one window. A function-local static, so every translation unit of the
// renderer's library sees the same one.
inline GraphicsMemory& graphicsMemory() {
    static GraphicsMemory memory;
    return memory;
}

// Which guest process the calling render thread serves. The embedder sets it (the render
// thread knows its process from rcSetPuid); 0 until then.
using GraphicsOwnerLookup = uint64_t (*)();
inline std::atomic<GraphicsOwnerLookup>& graphicsOwnerLookup() {
    static std::atomic<GraphicsOwnerLookup> lookup{nullptr};
    return lookup;
}
inline uint64_t currentGraphicsOwner() {
    GraphicsOwnerLookup lookup = graphicsOwnerLookup().load();
    return lookup ? lookup() : 0;
}

// Says each reason the window was not used once, through `log`.
class GraphicsRefusalLog {
   public:
    template <typename Log>
    void note(GrantRefusal why, Log log) {
        const size_t index = static_cast<size_t>(why);
        if (index >= kReasons || mSaid[index].exchange(true)) return;
        log(grantRefusalText(why));
    }

   private:
    static constexpr size_t kReasons = 7;
    std::atomic<bool> mSaid[kReasons] = {};
};

// The guest kernel's side of the grants, as dsa_graphics_memory.c does it, for tests: binding
// a grant to a file, which may then map it, and letting it go.
class GuestGrantTable {
   public:
    GuestGrantTable(uint8_t* slots, const uint8_t* grants) : mSlots(slots), mGrants(grants) {
        mLength = sharedLoad(grants + kGrantsDataLengthAt);
    }

    // DSA_GRAPHICS_MEMORY_BIND from `file`: 0, or the errno the driver returns. The driver
    // finds the entry whose key it is shown among as many as the header counts now, and checks
    // its offset and length.
    int bind(uint64_t file, uint64_t offset, uint64_t length, uint64_t key) {
        if (offset % kGraphicsGranule || length % kGraphicsGranule || length == 0 ||
            offset >= mLength || length > mLength - offset || key == 0) {
            return 22;  // EINVAL
        }
        const uint64_t count = sharedLoad(mGrants + kGrantsSlotsAt);
        uint64_t slot = count;
        for (uint64_t i = 0; i < count; ++i) {
            if (sharedLoad(entry(i) + kGrantKeyAt) == key) {
                slot = i;
                break;
            }
        }
        if (slot == count) return 13;  // EACCES
        const uint8_t* at = entry(slot);
        std::atomic_thread_fence(std::memory_order_acquire);
        const uint64_t seq = sharedLoad(at + kGrantSeqAt);
        if (sharedLoad(at + kGrantOffsetAt) != offset || sharedLoad(at + kGrantLengthAt) != length) {
            return 13;
        }
        if (mBound.count(slot)) return 16;  // EBUSY
        sharedStore(mSlots + releaseSlotAt(slot), slotValue(seq, kSlotBound));
        std::atomic_thread_fence(std::memory_order_seq_cst);
        if (sharedLoad(at + kGrantKeyAt) != key) {
            sharedStore(mSlots + releaseSlotAt(slot), slotValue(seq, kSlotReleased));
            return 13;
        }
        mBound[slot] = file;
        mBindings.push_back(Binding{file, slot, offset, length, seq});
        return 0;
    }

    // Whether `file` may map `size` bytes at `offset`: inside one grant it holds.
    bool mayMap(uint64_t file, uint64_t offset, uint64_t size) const {
        for (const Binding& binding : mBindings) {
            if (binding.file == file && offset >= binding.offset && size <= binding.length &&
                offset - binding.offset <= binding.length - size) {
                return true;
            }
        }
        return false;
    }

    // DSA_GRAPHICS_MEMORY_RELEASE from `file`.
    int release(uint64_t file, uint64_t offset) {
        for (size_t i = 0; i < mBindings.size(); ++i) {
            const Binding binding = mBindings[i];
            if (binding.file == file && binding.offset == offset) {
                letGo(i);
                return 0;
            }
        }
        return 22;
    }

    // The file closed: every grant it holds is let go of.
    void close(uint64_t file) {
        for (size_t i = mBindings.size(); i-- > 0;) {
            if (mBindings[i].file == file) letGo(i);
        }
    }

    // How many kReleasedNote words the driver sent the renderer.
    unsigned notes() const { return mNotes; }

   private:
    struct Binding {
        uint64_t file;
        uint64_t slot;
        uint64_t offset;
        uint64_t length;
        uint64_t seq;
    };

    const uint8_t* entry(uint64_t slot) const { return mGrants + grantEntryAt(slot); }

    void letGo(size_t i) {
        const Binding binding = mBindings[i];
        // The driver takes the mappings away first (unmap_mapping_range), then says so.
        mBound.erase(binding.slot);
        std::atomic_thread_fence(std::memory_order_seq_cst);
        sharedStore(mSlots + releaseSlotAt(binding.slot), slotValue(binding.seq, kSlotReleased));
        // Then reads the key: gone means the renderer revoked the grant already and may be
        // waiting for it, so the driver sends kReleasedNote.
        std::atomic_thread_fence(std::memory_order_seq_cst);
        if (sharedLoad(entry(binding.slot) + kGrantKeyAt) == 0) ++mNotes;
        mBindings.erase(mBindings.begin() + static_cast<std::ptrdiff_t>(i));
    }

    unsigned mNotes = 0;
    uint8_t* mSlots;
    const uint8_t* mGrants;
    uint64_t mLength = 0;
    // The entries bound, by slot: the file that holds each.
    std::map<uint64_t, uint64_t> mBound;
    std::vector<Binding> mBindings;
};

// What the renderer answers a guest that asks, with vkGetMemoryHostAddressInfoGOOGLE, about
// its graphics memory. A guest device asks once with no memory: the answer's address is
// kGraphicsMemoryHello, its size the region's length and its id the region's id, and from then
// on the renderer puts that device's host-visible memory in the region where it can. For a
// memory, the answer is the grant (offset, length, key) or VK_ERROR_FEATURE_NOT_PRESENT for one
// that is not in the region.
inline constexpr uint64_t kGraphicsMemoryHello = 0x4453414752414648ULL;  // "DSAGRAFH"

// A staging grant over a gralloc buffer's CPU upload or read back goes to the renderer as the
// DMA address rcUpdateColorBufferDMA and rcReadColorBufferDMA carry: the grant's offset in
// the data region with this tag in its top bits, which no guest physical address the goldfish
// DMA device gives has.
inline constexpr uint64_t kGraphicsDmaTag = 0xD5A0000000000000ULL;
inline constexpr uint64_t kGraphicsDmaTagMask = 0xFFF0000000000000ULL;

// A guest process's staging grant, mapped: where a gralloc buffer's planes are packed for a
// CPU upload, or where a read back lands, instead of in the stream.
struct SharedStaging {
    uint8_t* ptr = nullptr;
    uint64_t offset = 0;
    uint64_t length = 0;

    bool holds(uint64_t bytes) const { return ptr && bytes <= length; }
    // The address rcUpdateColorBufferDMA and rcReadColorBufferDMA carry for it.
    uint64_t dmaAddress() const { return kGraphicsDmaTag | offset; }
};

// A staging grant is the next MiB up from the copy that needs it, so a stream of pictures of
// one size asks for it once.
inline constexpr uint64_t stagingGrantBytes(uint64_t needed) {
    return (needed + (uint64_t(1) << 20) - 1) & ~((uint64_t(1) << 20) - 1);
}

// A staging grant up to this size stays with its device for the next copy. A larger one is
// let go of as soon as its copy is done, and its pages go back to the host. A device used to
// keep its largest grant for its whole life, so one capture of a 4096x4096 display (64 MiB)
// held 64 MiB of the shared memory in SurfaceFlinger from then on, though nothing that size
// was copied again. 16 MiB still keeps the copies that come in a stream: a 4K video picture
// (12 MiB) and a 2560x1440 window (15 MiB).
inline constexpr uint64_t kStagingKeepBytes = uint64_t(16) << 20;

inline constexpr bool keepStagingGrant(uint64_t grantBytes) {
    return grantBytes <= kStagingKeepBytes;
}

// The process pipe's request for a staging grant (hwcomposer, which has no Vulkan device):
// after the handshake the guest writes {kStagingRequest, 0, size} and the renderer answers
// {0 or -errno, 0, offset, length, key}. A size of 0 lets the process's staging grant go.
inline constexpr uint32_t kStagingRequest = 0x31475344;  // "DSG1"
struct StagingRequest {
    uint32_t op;
    uint32_t reserved;
    uint64_t size;
};
struct StagingReply {
    int32_t result;
    uint32_t reserved;
    uint64_t offset;
    uint64_t length;
    uint64_t key;
};

// The process pipe's word that says who the guest process is, so the renderer's memory report
// names its device and its ColorBuffers: after the handshake the guest writes
// {kIdentifyRequest, pid, name} once, and the renderer answers nothing. The name is the
// process's, as /proc/self/cmdline starts (an app's package name), cut to fit and ended with
// a 0. A renderer that does not know the word reads it as words it drops.
inline constexpr uint32_t kIdentifyRequest = 0x31495344;  // "DSI1"
struct ProcessIdentity {
    uint32_t op;
    uint32_t pid;
    char name[56];
};
static_assert(sizeof(ProcessIdentity) == 64, "the process pipe's identity is 64 bytes");

// Writes this process's name into `name` (`size` bytes, ended with a 0): the first word of
// /proc/self/cmdline, or "" where there is none.
inline void readProcessName(char* name, size_t size) {
    if (!name || size == 0) {
        return;
    }
    name[0] = '\0';
    std::FILE* file = std::fopen("/proc/self/cmdline", "rb");
    if (!file) {
        return;
    }
    const size_t read = std::fread(name, 1, size - 1, file);
    std::fclose(file);
    name[read] = '\0';
}

// The renderer's GL extension that says it takes all of the above.
inline constexpr const char kGraphicsMemoryExtension[] = "ANDROID_EMU_dsa_shared_graphics_memory";

}  // namespace dsa
