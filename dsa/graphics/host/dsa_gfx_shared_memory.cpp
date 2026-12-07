/*
 * Copyright 2026 The DSA Authors
 * SPDX-License-Identifier: Apache-2.0
 *
 * The graphics memory the host shares with the guest (dsa_graphics_memory.h): handing the
 * embedder's reservations of the grants table, the release slots and the data window, and its
 * way of backing and dropping pieces of the window and units of the table, to the renderer's
 * allocator.
 *
 * The embedder backs each piece and each unit with memory of its own (on Windows a section the
 * service makes and maps into the VM), so a piece the guest lets go of, or a unit of the table
 * none of whose entries is in use, gives its pages and its commit back to the host at once;
 * nothing here keeps a high-water mark or scrubs memory for reuse, since a new grant always
 * gets new memory.
 *
 * Kept apart from dsa_gfx_backend.cpp so the allocator's header meets no gfxstream header.
 */

#include "dsa_gfx_backend.h"
#include "dsa_gfx_memory.h"

#include <cstdio>

#include "dsa_graphics_memory.h"

void dsa_gfx_log_line(char severity, const char* message);

extern "C" DSA_GFX_EXPORT int dsa_gfx_set_shared_graphics_memory4(
    uint8_t* grants, uint64_t grants_length, uint8_t* slots, uint64_t slots_length,
    uint64_t table_units, uint8_t* window, uint64_t window_length, uint64_t cap,
    const uint64_t* piece_offsets, const uint64_t* piece_lengths, uint32_t piece_count,
    dsa_gfx_grow_piece_fn grow, dsa_gfx_shrink_piece_fn shrink,
    dsa_gfx_grow_table_fn grow_table, dsa_gfx_shrink_table_fn shrink_table, void* context) {
    dsa::GraphicsMemory& memory = dsa::graphicsMemory();
    if (!grants || !slots || !window || window_length == 0) {
        memory.detach();
        return 0;
    }
    const char* failure = nullptr;
    if (!memory.attach(grants, grants_length, slots, slots_length, table_units, window,
                       window_length, cap, piece_offsets, piece_lengths, piece_count, grow,
                       shrink, grow_table, shrink_table, context, &failure)) {
        char line[240];
        std::snprintf(line, sizeof(line),
                      "graphics memory: %s; host-visible memory is copied through the stream",
                      failure ? failure : "the memory the service shares cannot be used");
        dsa_gfx_log_line('W', line);
        return -1;
    }
    /* Grants an earlier renderer made were revoked by the attach: the trim takes them back
     * once the guest lets go. */
    dsa_gfx_trim_work();
    /* The embedder says in its own log that the window is in use. */
    return 0;
}

extern "C" DSA_GFX_EXPORT int dsa_gfx_get_shared_graphics_memory_stats(
    dsa_gfx_shared_memory_stats* stats) {
    if (!stats) return -1;
    dsa::GraphicsMemory& memory = dsa::graphicsMemory();
    memory.reclaim();
    const dsa::GraphicsMemory::Stats now = memory.stats();
    stats->region_bytes = now.regionBytes;
    stats->granted_bytes = now.grantedBytes;
    stats->held_bytes = now.heldBytes;
    stats->grants = now.grants;
    stats->reserved = 0;
    return now.regionBytes ? 0 : -1;
}
