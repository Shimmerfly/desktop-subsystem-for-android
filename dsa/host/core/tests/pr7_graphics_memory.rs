//! What the service makes for the graphics memory it shares with the guest: the window's size,
//! the grants table's header, the device the guest finds it on, and the pieces that back it,
//! which grow when the renderer needs memory and go back to the host when the guest lets go.

use std::sync::{Arc, Mutex};

use dsa_host_core::graphics_memory::{
    cap_class_count, cap_class_granules, cap_layout_bytes, data_window, grants_bar_bytes,
    high_mmio_gap_mb, kernel_parameter, slots_bar_bytes, table_slots, table_unit_of,
    table_units_max, write_grants_header, BarRange, ConfigSpace, DataWindow, GraphicsMemoryHost,
    GraphicsPieces, PieceMapper, PieceRefusal, BAR_DATA, BAR_GRANTS, BAR_SLOTS,
    CAPPED_WINDOW_LIMIT_BYTES, DATA_NAME, GRANTS_MAGIC, GRANTS_NAME, GRANT_ENTRY_BYTES, GRANULE,
    PCI_DEVICE_ID, PCI_SUBSYSTEM_ID, PCI_SUBSYSTEM_VENDOR_ID, PCI_VENDOR_ID,
    RELEASE_SLOT_ENTRY_BYTES, TABLE_UNIT_BYTES, UNIT_SLOTS, UNIT_SLOT_BYTES, UNIT_TABLE_BYTES,
};

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

/// The platform adapter's fake: what it committed and what is resident now, and every call it
/// was given.
#[derive(Default, Clone)]
struct FakeHost {
    state: Arc<Mutex<HostState>>,
}

#[derive(Default)]
struct HostState {
    committed: u64,
    /// What the host can still commit; `None` for no limit.
    limit: Option<u64>,
    resident: u64,
    calls: Vec<String>,
    /// What was put into the guest's bars and taken out of them, in order.
    bar_calls: Vec<String>,
    /// The VM will not let a range go (its host could not take it out).
    keeps_ranges: bool,
}

impl FakeHost {
    fn limited(limit: u64) -> FakeHost {
        let host = FakeHost::default();
        host.state.lock().unwrap().limit = Some(limit);
        host
    }
    fn committed(&self) -> u64 {
        self.state.lock().unwrap().committed
    }
    fn resident(&self) -> u64 {
        self.state.lock().unwrap().resident
    }
    fn calls(&self) -> Vec<String> {
        self.state.lock().unwrap().calls.clone()
    }
    fn bar_calls(&self) -> Vec<String> {
        std::mem::take(&mut self.state.lock().unwrap().bar_calls)
    }
    fn keeping_ranges() -> FakeHost {
        let host = FakeHost::default();
        host.state.lock().unwrap().keeps_ranges = true;
        host
    }
    /// The guest or the GPU writes every page of what is backed.
    fn touch_all(&self) {
        let mut state = self.state.lock().unwrap();
        state.resident = state.committed;
    }
}

impl PieceMapper for FakeHost {
    fn map(&mut self, offset: u64, length: u64) -> Result<String, PieceRefusal> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!("map {offset:#x} {length:#x}"));
        if state
            .limit
            .is_some_and(|limit| state.committed + length > limit)
        {
            return Err(PieceRefusal::CommitRefused("1455".into()));
        }
        state.committed += length;
        Ok(format!("piece-{offset:#x}"))
    }
    fn unmap(&mut self, offset: u64, length: u64) {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!("unmap {offset:#x} {length:#x}"));
        state.committed -= length;
        state.resident = state.resident.saturating_sub(length);
    }
    fn map_table(&mut self, unit: u64) -> Result<String, PieceRefusal> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!("map table {unit}"));
        if state
            .limit
            .is_some_and(|limit| state.committed + TABLE_UNIT_BYTES > limit)
        {
            return Err(PieceRefusal::CommitRefused("1455".into()));
        }
        state.committed += TABLE_UNIT_BYTES;
        Ok(format!("table-{unit}"))
    }
    fn unmap_table(&mut self, unit: u64) {
        let mut state = self.state.lock().unwrap();
        state.calls.push(format!("unmap table {unit}"));
        state.committed -= TABLE_UNIT_BYTES;
        state.resident = state.resident.saturating_sub(TABLE_UNIT_BYTES);
    }
    fn place(&mut self, range: BarRange) -> Result<(), String> {
        self.state
            .lock()
            .unwrap()
            .bar_calls
            .push(format!("place {}", bar_range(range)));
        Ok(())
    }
    fn unplace(&mut self, range: BarRange) -> bool {
        let mut state = self.state.lock().unwrap();
        state
            .bar_calls
            .push(format!("unplace {}", bar_range(range)));
        !state.keeps_ranges
    }
}

fn bar_range(range: BarRange) -> String {
    match range {
        BarRange::FirstUnit => "first unit".into(),
        BarRange::TableUnit(unit) => format!("table {unit}"),
        BarRange::Piece { offset, length } => format!("piece {offset:#x} {length:#x}"),
    }
}

fn no_cap(host_memory: u64) -> DataWindow {
    data_window(None, host_memory).unwrap()
}

#[test]
fn pr7_the_window_has_no_cap_but_the_hosts_memory_unless_one_is_set() {
    // No setting: as large as the host's memory, a power of two, and no cap.
    assert_eq!(
        data_window(None, 32 * GIB),
        Some(DataWindow {
            window_bytes: 32 * GIB,
            cap_bytes: None
        })
    );
    assert_eq!(data_window(None, 24 * GIB).unwrap().window_bytes, 32 * GIB);
    // A host that does not say its memory still gets a window far past the old 512 MiB.
    assert!(data_window(None, 0).unwrap().window_bytes >= 16 * GIB);
    // A cap the user set: kept exactly, in whole granules. The window holds the cap's layout,
    // in which a grant that fits under the cap always finds a free range, so the cap, never
    // the window's end or its free ranges, is what refuses a piece. 768 MiB: fifteen classes,
    // 23 GiB, a 32 GiB window (it was the 1 GiB power of two past the cap, whose free ranges ran
    // out before the cap once grants came and went).
    assert_eq!(cap_layout_bytes(768 * MIB), Some(23 * GIB));
    assert_eq!(
        data_window(Some(768), 32 * GIB),
        Some(DataWindow {
            window_bytes: 32 * GIB,
            cap_bytes: Some(768 * MIB)
        })
    );
    // 512 MiB: fourteen classes of 1 GiB.
    assert_eq!(cap_layout_bytes(512 * MIB), Some(14 * GIB));
    assert_eq!(
        data_window(Some(512), 32 * GIB),
        Some(DataWindow {
            window_bytes: 16 * GIB,
            cap_bytes: Some(512 * MIB)
        })
    );
    // The layout does not grow with the host's memory, and a small host gets it too.
    assert_eq!(
        data_window(Some(512), 8 * GIB).unwrap().window_bytes,
        16 * GIB
    );
    assert_eq!(data_window(Some(512), 0).unwrap().window_bytes, 16 * GIB);
    // A cap whose layout passes both the window with no cap and 64 GiB (4 GiB: 136 GiB) gets
    // the larger of the two, past the cap still.
    assert_eq!(
        data_window(Some(4096), 32 * GIB),
        Some(DataWindow {
            window_bytes: 64 * GIB,
            cap_bytes: Some(4 * GIB)
        })
    );
    assert_eq!(
        data_window(Some(4096), 256 * GIB).unwrap().window_bytes,
        256 * GIB
    );
    // A cap past even that: the power of two past the cap.
    assert_eq!(
        data_window(Some(100 * 1024), 32 * GIB)
            .unwrap()
            .window_bytes,
        128 * GIB
    );
    assert_eq!(data_window(Some(u64::MAX), 32 * GIB), None);
    // Too small to hold one 16 MiB block.
    assert_eq!(data_window(Some(8), 32 * GIB), None);
}

#[test]
fn pr7_zero_still_turns_the_graphics_memory_off() {
    assert_eq!(data_window(Some(0), 32 * GIB), None);
}

#[test]
fn pr7_the_window_grows_past_512_mib_without_a_copy_while_the_host_has_memory() {
    let host = FakeHost::default();
    let mut pieces = GraphicsPieces::new(no_cap(16 * GIB), host.clone());
    // A game's host-visible memory: forty-eight 64 MiB blocks, 3 GiB, six times the old region.
    for block in 0..48u64 {
        let piece = pieces.grow(block * 64 * MIB, 64 * MIB).unwrap();
        assert_eq!(piece.offset, block * 64 * MIB);
        assert_eq!(piece.name, format!("piece-{:#x}", block * 64 * MIB));
    }
    assert_eq!(pieces.backed_bytes(), 3 * GIB);
    assert_eq!(host.committed(), 3 * GIB);
}

#[test]
fn pr7_a_piece_the_host_cannot_commit_is_refused_so_the_allocation_takes_the_copy_path() {
    let host = FakeHost::limited(128 * MIB);
    let mut pieces = GraphicsPieces::new(no_cap(16 * GIB), host.clone());
    pieces.grow(0, 128 * MIB).unwrap();
    assert!(matches!(
        pieces.grow(128 * MIB, 16 * MIB),
        Err(PieceRefusal::CommitRefused(_))
    ));
    // Nothing was backed for the refused piece.
    assert_eq!(pieces.backed_bytes(), 128 * MIB);
    assert_eq!(pieces.pieces().len(), 1);
}

#[test]
fn nfr2_a_piece_let_go_returns_its_commit_and_its_pages_while_the_vm_runs() {
    let host = FakeHost::default();
    let mut pieces = GraphicsPieces::new(no_cap(16 * GIB), host.clone());
    pieces.grow(0, 256 * MIB).unwrap();
    pieces.grow(256 * MIB, 64 * MIB).unwrap();
    host.touch_all();
    assert_eq!(host.committed(), 320 * MIB);
    assert_eq!(host.resident(), 320 * MIB);
    // The app closed: its 256 MiB block goes back, commit and pages, and the high-water mark
    // is not kept.
    assert!(pieces.shrink(0));
    assert_eq!(host.committed(), 64 * MIB);
    assert_eq!(host.resident(), 64 * MIB);
    assert_eq!(pieces.backed_bytes(), 64 * MIB);
    // A second let-go of the same piece does nothing.
    assert!(!pieces.shrink(0));
    assert_eq!(host.committed(), 64 * MIB);
    // The room is used again, by a new piece that reads as zeros.
    pieces.grow(0, 16 * MIB).unwrap();
    assert_eq!(host.committed(), 80 * MIB);
    // The VM stops: everything goes back.
    pieces.clear();
    assert_eq!(host.committed(), 0);
    assert_eq!(host.resident(), 0);
}

#[test]
fn pr7_the_cap_setting_still_caps() {
    let host = FakeHost::default();
    let window = data_window(Some(512), 32 * GIB).unwrap();
    let mut pieces = GraphicsPieces::new(window, host.clone());
    pieces.grow(0, 256 * MIB).unwrap();
    pieces.grow(256 * MIB, 256 * MIB).unwrap();
    assert_eq!(
        pieces.grow(512 * MIB, 16 * MIB),
        Err(PieceRefusal::CapReached)
    );
    // Under the cap again once a piece goes back.
    assert!(pieces.shrink(0));
    pieces.grow(512 * MIB, 16 * MIB).unwrap();
    assert_eq!(host.committed(), 272 * MIB);
}

#[test]
fn pr7_a_1023_mib_cap_refuses_a_piece_past_it_for_the_cap_wherever_it_lies() {
    // The window was the 1 GiB power of two past the cap, so once 1023 MiB was held the
    // renderer had 1 MiB of range left and refused a 16 MiB grant as "no free range" without
    // asking. Now the window holds the cap's layout, so the renderer finds a range for it and
    // asks, and the cap is what refuses, wherever in the window the piece lies.
    let cap = 1023 * MIB;
    let window = data_window(Some(1023), 32 * GIB).unwrap();
    assert_eq!(window.cap_bytes, Some(cap));
    assert_eq!(window.window_bytes, 32 * GIB);
    assert!(cap_layout_bytes(cap).unwrap() <= window.window_bytes);
    let host = FakeHost::default();
    let mut pieces = GraphicsPieces::new(window, host.clone());
    for piece in 0..1023u64 {
        pieces.grow(piece * MIB, MIB).unwrap();
    }
    assert_eq!(pieces.backed_bytes(), cap);
    for offset in [GIB, 16 * GIB, window.window_bytes - 16 * MIB] {
        assert_eq!(pieces.grow(offset, 16 * MIB), Err(PieceRefusal::CapReached));
    }
    assert_eq!(pieces.grow(GIB, GRANULE), Err(PieceRefusal::CapReached));
    assert_eq!(host.committed(), cap);
    // Pieces let go of in the middle: what fits under the cap again is backed, away from them.
    for piece in [100u64, 300, 500, 700] {
        assert!(pieces.shrink(piece * MIB));
    }
    pieces.grow(16 * GIB, 4 * MIB).unwrap();
    assert_eq!(host.committed(), cap);
}

#[test]
fn pr7_a_capped_window_holds_a_layout_in_which_only_the_cap_refuses_a_grant() {
    // Every cap up to 2 GiB, on any host, gets a window that holds its layout; past the window
    // with no cap only when that is under 64 GiB, so the guest's physical addresses stay where
    // a 64 GiB host's do with no cap.
    for host_memory in [0, 8 * GIB, 16 * GIB, 32 * GIB] {
        for mb in 16..=2048u64 {
            let window = data_window(Some(mb), host_memory).unwrap();
            let cap = window.cap_bytes.unwrap();
            assert!(window.window_bytes.is_power_of_two(), "{mb} MiB");
            assert!(
                cap_layout_bytes(cap).unwrap() <= window.window_bytes,
                "{mb} MiB"
            );
            assert!(window.window_bytes > cap, "{mb} MiB");
            assert!(window.window_bytes <= CAPPED_WINDOW_LIMIT_BYTES, "{mb} MiB");
        }
    }
    // The layout: classes up to the one whose slot holds the whole cap, each with room for
    // twice the cap in whole slots, so a grant that fits under the cap always finds a slot.
    for granules in [1u64, 2, 3, 256, 12288, 16368, 16384, 32768] {
        let classes = cap_class_count(granules);
        assert!(1u64 << (classes - 1) >= granules, "{granules}");
        assert!(
            classes == 1 || 1u64 << (classes - 2) < granules,
            "{granules}"
        );
        for class in 0..classes {
            let region = cap_class_granules(granules, class);
            assert!(region >= 2 * granules, "{granules} {class}");
            assert_eq!(region % (1 << class), 0, "{granules} {class}");
            assert!(region < 2 * granules + (1 << class), "{granules} {class}");
        }
    }
    assert_eq!(cap_class_count(0), 0);
    // A 1023 MiB cap: fifteen classes, the last of 16384 granules, 30 GiB in all.
    assert_eq!(cap_class_count(16368), 15);
    assert_eq!(cap_layout_bytes(1023 * MIB), Some(491_328 * GRANULE));
    // The renderer lays a capped window out the same way.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let header =
        std::fs::read_to_string(root.join("graphics/include/dsa_graphics_memory.h")).unwrap();
    for line in [
        "    while ((uint64_t(1) << cls) < granules) ++cls;",
        "    return capGranules ? capClassOf(capGranules) + 1 : 0;",
        "    return (2 * capGranules + slot - 1) / slot * slot;",
        "        total += capClassGranules(capGranules, cls);",
    ] {
        assert!(header.contains(line), "{line}");
    }
}

#[test]
fn nfr2_nothing_grows_or_shrinks_without_an_allocation_or_a_release() {
    let host = FakeHost::default();
    let pieces = Mutex::new(GraphicsPieces::new(no_cap(16 * GIB), host.clone()));
    // Made and kept: nothing is backed and the adapter is not called.
    assert!(host.calls().is_empty());
    assert_eq!(pieces.window().window_bytes, 16 * GIB);
    assert!(GraphicsMemoryHost::pieces(&pieces).is_empty());
    assert!(host.calls().is_empty());
    // One allocation makes one piece; one release drops it; nothing else calls the adapter.
    GraphicsMemoryHost::grow(&pieces, 0, 16 * MIB).unwrap();
    assert!(GraphicsMemoryHost::shrink(&pieces, 0));
    assert_eq!(
        host.calls(),
        vec!["map 0x0 0x1000000", "unmap 0x0 0x1000000"]
    );
}

#[test]
fn pr7_a_piece_outside_the_window_or_over_another_is_refused() {
    let host = FakeHost::default();
    let mut pieces = GraphicsPieces::new(data_window(Some(64), 0).unwrap(), host.clone());
    let end = pieces.window().window_bytes;
    assert_eq!(pieces.grow(0, 0), Err(PieceRefusal::Outside));
    assert_eq!(
        pieces.grow(GRANULE / 2, GRANULE),
        Err(PieceRefusal::Outside)
    );
    // Past the window's end, which lies past the cap.
    assert_eq!(pieces.grow(0, end + GRANULE), Err(PieceRefusal::Outside));
    assert_eq!(pieces.grow(end, GRANULE), Err(PieceRefusal::Outside));
    pieces.grow(GRANULE, 4 * GRANULE).unwrap();
    assert_eq!(pieces.grow(0, 2 * GRANULE), Err(PieceRefusal::Overlaps));
    assert_eq!(
        pieces.grow(4 * GRANULE, GRANULE),
        Err(PieceRefusal::Overlaps)
    );
    pieces.grow(5 * GRANULE, GRANULE).unwrap();
    pieces.grow(0, GRANULE).unwrap();
    assert_eq!(host.committed(), 6 * GRANULE);
}

#[test]
fn pr7_renderer_restart_finds_every_piece_still_backed() {
    let host = FakeHost::default();
    let pieces = Mutex::new(GraphicsPieces::new(no_cap(16 * GIB), host.clone()));
    GraphicsMemoryHost::grow(&pieces, 0, 16 * MIB).unwrap();
    GraphicsMemoryHost::grow(&pieces, 64 * MIB, 32 * MIB).unwrap();
    // The renderer starts again: it learns which pieces exist, and drops each the guest no
    // longer holds; every one of them comes back.
    let found = GraphicsMemoryHost::pieces(&pieces);
    assert_eq!(
        found
            .iter()
            .map(|p| (p.offset, p.length))
            .collect::<Vec<_>>(),
        vec![(0, 16 * MIB), (64 * MIB, 32 * MIB)]
    );
    for piece in found {
        assert!(GraphicsMemoryHost::shrink(&pieces, piece.offset));
    }
    assert_eq!(host.committed(), 0);
}

#[test]
fn pr7_the_device_shows_its_bars_as_the_guest_probes_them() {
    let window = no_cap(32 * GIB);
    let mut config = ConfigSpace::new(&window);
    assert_eq!(
        config.read(0x00),
        u32::from(PCI_VENDOR_ID) | (u32::from(PCI_DEVICE_ID) << 16)
    );
    assert_eq!(
        config.read(0x2C),
        u32::from(PCI_SUBSYSTEM_VENDOR_ID) | (u32::from(PCI_SUBSYSTEM_ID) << 16)
    );
    // Room for a grant of one granule in every granule of the window: 65 units of the table.
    assert_eq!(table_units_max(&window), 65);
    assert_eq!(config.bar_size(BAR_GRANTS), 64 * MIB);
    assert_eq!(config.bar_size(BAR_GRANTS), grants_bar_bytes(&window));
    assert_eq!(config.bar_size(BAR_SLOTS), 8 * MIB);
    assert_eq!(config.bar_size(BAR_SLOTS), slots_bar_bytes(&window));
    assert_eq!(config.bar_size(BAR_DATA), 32 * GIB);
    // Sizing the data bar as the guest does: all ones in both halves, read back.
    config.write(0x20, 0xFFFF_FFFF);
    config.write(0x24, 0xFFFF_FFFF);
    assert_eq!(config.read(0x20), 0xC);
    assert_eq!(config.read(0x24), 0xFFFF_FFF8);
    let probed = config.probed_bars();
    assert_eq!(probed[4], 0xC);
    assert_eq!(probed[5], 0xFFFF_FFF8);
    assert_eq!(probed[0], 0xFC00_0004);
    assert_eq!(probed[1], 0xFFFF_FFFF);
    // Placed: the address comes back masked to the bar's alignment.
    config.write(0x20, 0x0000_0000);
    config.write(0x24, 0x0000_0010);
    assert_eq!(config.bar_address(BAR_DATA), 0x10_0000_0000);
    config.write(0x10, 0x8000_0123);
    config.write(0x14, 0x0000_000F);
    assert_eq!(config.bar_address(BAR_GRANTS), 0xF_8000_0000);
    assert_eq!(config.read(0x10), 0x8000_0004);
    // Memory decoding goes on and off with the command register; the header reads as type 0.
    config.write(0x04, 0x0006);
    assert_eq!(config.read(0x04), 0x0006);
    assert_eq!(config.read(0x0C), 0);
    // The window and the table's bars fit in the high MMIO room the VM is given.
    assert!(high_mmio_gap_mb(&window) * MIB >= 2 * (32 * GIB + 64 * MIB + 8 * MIB));
}

#[test]
fn pr7_the_table_never_refuses_a_grant_while_the_window_has_room() {
    // A grant is at least one granule, so a window holds at most a grant per granule: the
    // table may grow to hold that many, whatever the window.
    let mut window = 16 * MIB;
    while window <= 1024 * GIB {
        let data = DataWindow {
            window_bytes: window,
            cap_bytes: None,
        };
        assert!(
            table_slots(table_units_max(&data)) >= window / GRANULE,
            "{window}"
        );
        assert!(table_units_max(&data) * UNIT_TABLE_BYTES <= grants_bar_bytes(&data));
        assert!(table_units_max(&data) * UNIT_SLOT_BYTES <= slots_bar_bytes(&data));
        window *= 2;
    }
}

#[test]
fn pr7_the_table_grows_by_units_past_16383_grants_while_the_host_has_memory() {
    let host = FakeHost::default();
    let mut pieces = GraphicsPieces::new(no_cap(32 * GIB), host.clone());
    assert_eq!(pieces.table_units(), 1);
    assert_eq!(table_slots(1), 8191);
    // Past the 16383 entries the table had: a unit at a time, each committed whole.
    for unit in 1..4 {
        let piece = pieces.grow_table(unit).expect("the host has memory");
        assert_eq!(piece.offset, unit);
        assert_eq!(piece.length, TABLE_UNIT_BYTES);
        assert_eq!(piece.name, format!("table-{unit}"));
    }
    assert_eq!(pieces.table_units(), 4);
    assert!(table_slots(pieces.table_units()) > 16383);
    assert_eq!(host.committed(), 3 * TABLE_UNIT_BYTES);
    assert_eq!(pieces.table_bytes(), 3 * TABLE_UNIT_BYTES);
    // Only at its end, and never past the most the window needs.
    assert_eq!(pieces.grow_table(6), Err(PieceRefusal::Outside));
    let mut small = GraphicsPieces::new(no_cap(16 * MIB), FakeHost::default());
    assert_eq!(table_units_max(&small.window()), 1);
    assert_eq!(small.grow_table(1), Err(PieceRefusal::Outside));
    // A unit the host will not commit is refused, and the allocation is copied.
    let mut limited = GraphicsPieces::new(no_cap(32 * GIB), FakeHost::limited(GRANULE));
    assert!(matches!(
        limited.grow_table(1),
        Err(PieceRefusal::CommitRefused(_))
    ));
    assert_eq!(limited.table_units(), 1);
    // The units a renderer that starts again maps, by name.
    let listed = pieces.table_pieces();
    assert_eq!(listed.len(), 3);
    assert_eq!(listed[2].offset, 3);
    assert_eq!(listed[2].name, "table-3");
}

#[test]
fn nfr2_a_table_unit_let_go_returns_its_commit_while_the_vm_runs() {
    let host = FakeHost::default();
    let pieces = std::sync::Mutex::new(GraphicsPieces::new(no_cap(32 * GIB), host.clone()));
    for unit in 1..4 {
        pieces.grow_table(unit).unwrap();
    }
    host.touch_all();
    // Only the last unit goes, and never the first, which holds the header.
    assert!(!pieces.shrink_table(2));
    assert!(pieces.shrink_table(3));
    assert!(pieces.shrink_table(2));
    assert!(!pieces.shrink_table(0));
    assert_eq!(pieces.table_pieces().len(), 1);
    assert_eq!(host.committed(), TABLE_UNIT_BYTES);
    assert_eq!(host.resident(), TABLE_UNIT_BYTES);
    // The VM stops: every unit past the first goes with its pieces.
    pieces.lock().unwrap().clear();
    assert_eq!(host.committed(), 0);
    assert_eq!(pieces.table_pieces().len(), 0);
    assert_eq!(
        host.calls()
            .iter()
            .filter(|call| call.starts_with("unmap table"))
            .count(),
        3
    );
}

#[test]
fn pr7_the_grants_header_is_the_one_the_renderer_and_the_kernel_read() {
    assert_eq!(GRANT_ENTRY_BYTES, 64);
    assert_eq!(RELEASE_SLOT_ENTRY_BYTES, 8);
    assert_eq!(UNIT_SLOTS, 8192);
    assert_eq!(UNIT_TABLE_BYTES, 512 * 1024);
    assert_eq!(UNIT_SLOT_BYTES, 64 * 1024);
    assert_eq!(TABLE_UNIT_BYTES, 576 * 1024);
    assert_eq!(table_unit_of(8190), 0);
    assert_eq!(table_unit_of(8191), 1);
    let mut table = vec![0xFFu8; 128];
    assert!(write_grants_header(&mut table, 0x1234, 32 * GIB, 0));
    assert_eq!(&table[..8], &GRANTS_MAGIC);
    let field = |at: usize| u64::from_le_bytes(table[at..at + 8].try_into().unwrap());
    assert_eq!(field(8), 0x1234);
    assert_eq!(field(16), 32 * GIB);
    assert_eq!(field(24), GRANULE);
    assert_eq!(field(32), 0);
    // No renderer has taken it over yet, and sequence numbers start at 1.
    assert_eq!(field(40), 0);
    assert_eq!(field(48), 1);
    assert_eq!(field(56), table_slots(1));
    assert!(!write_grants_header(&mut [0u8; 16], 1, 32 * GIB, 0));
    // The renderer's and the guest kernel's layout.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let header =
        std::fs::read_to_string(root.join("graphics/include/dsa_graphics_memory.h")).unwrap();
    for line in [
        "inline constexpr char kGrantsMagic[8] = {'D', 'S', 'A', 'G', 'R', 'N', 'T', '3'};",
        "inline constexpr uint64_t kGraphicsGranule = 64 * 1024;",
        "inline constexpr uint64_t kGrantsHeaderBytes = 64;",
        "inline constexpr uint64_t kGrantsRegionIdAt = 8;",
        "inline constexpr uint64_t kGrantsDataLengthAt = 16;",
        "inline constexpr uint64_t kGrantsGranuleAt = 24;",
        "inline constexpr uint64_t kGrantsAckBytesAt = 32;",
        "inline constexpr uint64_t kGrantsGenerationAt = 40;",
        "inline constexpr uint64_t kGrantsNextSeqAt = 48;",
        "inline constexpr uint64_t kGrantsSlotsAt = 56;",
        "inline constexpr uint64_t kGrantEntryBytes = 64;",
        "inline constexpr uint64_t kReleaseSlotEntryBytes = 8;",
        "inline constexpr uint64_t kUnitSlots = 8192;",
        "inline constexpr uint64_t kUnitTableBytes = kUnitSlots * kGrantEntryBytes;",
        "inline constexpr uint64_t kUnitSlotBytes = kUnitSlots * kReleaseSlotEntryBytes;",
        "return windowLength / kGraphicsGranule / kUnitSlots + 1;",
    ] {
        assert!(header.contains(line), "{line}");
    }
    let kernel =
        std::fs::read_to_string(root.join("kernel/patches/dsa-shared-memory.patch")).unwrap();
    for line in [
        "+#define DSA_GRANTS_MAGIC \"DSAGRNT3\"",
        "+#define DSA_UNIT_SLOTS 8192ULL",
        "+#define DSA_GRANT_ENTRY_BYTES 64",
        "+#define DSA_RELEASE_SLOT_ENTRY_BYTES 8",
        "+#define DSA_GRANTS_SLOTS_AT 56",
        &format!("+#define DSA_GFX_PCI_VENDOR {PCI_VENDOR_ID:#06x}"),
        &format!("+#define DSA_GFX_PCI_DEVICE {PCI_DEVICE_ID:#06x}"),
        &format!("+#define DSA_GFX_PCI_SUBVENDOR {PCI_SUBSYSTEM_VENDOR_ID:#06x}"),
        &format!("+#define DSA_GFX_PCI_SUBDEVICE {PCI_SUBSYSTEM_ID:#06x}"),
    ] {
        assert!(kernel.contains(line), "{line}");
    }
}

#[test]
fn pr7_a_host_with_fixed_regions_tells_the_guest_both_in_one_kernel_parameter() {
    assert_eq!(GRANTS_NAME, "graphics_grants");
    assert_eq!(DATA_NAME, "graphics_memory");
    assert_eq!(
        kernel_parameter((0x1_1000_0000, 2 * MIB), (0x1_1020_0000, 256 * MIB)).as_deref(),
        Some("0x110000000,2097152,0x110200000,268435456")
    );
    assert_eq!(
        kernel_parameter((0, 2 * MIB), (0x1_1020_0000, 256 * MIB)),
        None
    );
    assert_eq!(
        kernel_parameter((0x1_1000_0000, 2 * MIB), (0x1_1020_0000, 0)),
        None
    );
}

#[test]
fn pr7_a_refused_device_falls_back_to_fixed_regions_the_guest_maps_not_to_copies() {
    use dsa_host_core::graphics_memory::{
        fixed_regions, FIXED_DEFAULT_DATA_BYTES, FIXED_MAX_DATA_BYTES, FIXED_SLOT_BYTES,
        FIXED_TABLE_UNITS, SHARED_REGION_GRANULARITY,
    };
    // No cap: 512 MiB, the size the region had before the device.
    let window = data_window(None, 32 * GIB).unwrap();
    let fixed = fixed_regions(&window);
    assert_eq!(fixed.data_bytes, FIXED_DEFAULT_DATA_BYTES);
    assert_eq!(fixed.data_bytes, 512 * MIB);
    // Every unit of the table the kernel reads, committed; the region in whole HCS units.
    assert_eq!(fixed.table_bytes, FIXED_TABLE_UNITS * UNIT_TABLE_BYTES);
    assert_eq!(fixed.grants_bytes, 2 * MIB);
    assert_eq!(fixed.grants_bytes % SHARED_REGION_GRANULARITY, 0);
    // The release slots the guest kernel reads at the start of a fixed data region.
    assert_eq!(FIXED_SLOT_BYTES, 0x20000);
    assert_eq!(FIXED_SLOT_BYTES, FIXED_TABLE_UNITS * UNIT_SLOT_BYTES);
    let kernel = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../kernel/patches/dsa-shared-memory.patch"),
    )
    .unwrap();
    assert!(kernel.contains("+#define DSA_FIXED_SLOT_BYTES 0x20000ULL"));
    // A cap is kept in whole units; one past what two units of slots cover is held to it, and
    // every size's table fits the units the guest reads, so no grant is refused for the table.
    let capped = fixed_regions(&data_window(Some(100), 32 * GIB).unwrap());
    assert_eq!(capped.data_bytes, 100 * MIB);
    let odd = fixed_regions(&data_window(Some(101), 32 * GIB).unwrap());
    assert_eq!(odd.data_bytes, 102 * MIB);
    let large = fixed_regions(&data_window(Some(4096), 32 * GIB).unwrap());
    assert_eq!(large.data_bytes, FIXED_MAX_DATA_BYTES);
    for data in [capped.data_bytes, fixed.data_bytes, large.data_bytes] {
        let window = DataWindow {
            window_bytes: data,
            cap_bytes: None,
        };
        assert!(table_units_max(&window) <= FIXED_TABLE_UNITS, "{data}");
        assert!(data / GRANULE <= table_slots(FIXED_TABLE_UNITS), "{data}");
    }
    // The header names the slots, which is how the renderer knows the regions are fixed.
    let mut table = vec![0u8; 64];
    assert!(write_grants_header(
        &mut table,
        7,
        fixed.data_bytes,
        FIXED_SLOT_BYTES
    ));
    assert_eq!(&table[32..40], &FIXED_SLOT_BYTES.to_le_bytes());
}

/// A VM whose host refused the graphics memory device this boot: it started without it, and
/// says what refused it.
struct DeviceRefusedLauncher;

const DEVICE_REFUSED: &str = "Android did not start with the device it comes through (HCS \
                              would not let the service host the VM's devices (0x80070032))";

impl dsa_host_core::session::GuestLauncher for DeviceRefusedLauncher {
    fn start(&mut self, _: &dsa_protocol::auth::BootSecret) -> Result<(), String> {
        Ok(())
    }
    fn stop(&mut self, _: std::time::Duration) -> Result<(), String> {
        Ok(())
    }
    fn vm_id(&self) -> Option<String> {
        Some("a3c1e2f0-0000-4000-8000-000000000001".into())
    }
    fn graphics_memory_unavailable(&self) -> Option<String> {
        Some(DEVICE_REFUSED.into())
    }
}

#[test]
fn pr7_a_refused_device_still_runs_android_with_the_copy_path_and_records_no_failed_start() {
    use dsa_host_core::handshake::ControlHandshake;
    use dsa_host_core::host_api::{HostApiClient, PerUser, UserAndroid};
    use dsa_host_core::host_api_conformance::RunningService;
    use dsa_host_core::session::{Session, SessionConfig, SessionState};
    use std::time::{Duration, Instant};
    const WAIT: Duration = Duration::from_secs(10);

    let (control, _guest) = dsa_transport::memory::pair();
    let session = Arc::new(Session::new(
        DeviceRefusedLauncher,
        Box::new(control),
        ControlHandshake::new("dsa-host test", WAIT),
        SessionConfig {
            connect_timeout: WAIT,
            stop_timeout: WAIT,
            ..SessionConfig::default()
        },
    ));
    let android = session.clone();
    let (listener, mut connector) = dsa_transport::local::pair();
    let _service = RunningService::start(
        Box::new(listener),
        Arc::new(PerUser::new(move |_: &str| {
            Ok(android.clone() as Arc<dyn UserAndroid>)
        })),
    );
    // The session rings at each change of its state, the VM's ID among them.
    let changed = dsa_host_core::queue::Bell::new();
    session.ring_on_change(&changed);
    session.start();
    let deadline = Instant::now() + WAIT;
    let mut seen = 0;
    while session.vm_id().is_none() {
        assert!(Instant::now() < deadline, "the VM never ran");
        changed.wait_until(&mut seen, Some(deadline));
    }
    changed.close();

    // The VM runs; no failed start is recorded.
    assert_ne!(session.state(), SessionState::Stopped);
    assert!(
        session.last_reason().is_none(),
        "{:?}",
        session.last_reason()
    );
    assert!(session.graphics_memory().is_none());
    assert_eq!(
        session.graphics_memory_unavailable().as_deref(),
        Some(DEVICE_REFUSED)
    );

    // The renderer and the user read why, and every allocation takes the copy path.
    let mut client = HostApiClient::connect(&mut connector, "test", WAIT).unwrap();
    let list = client.list_graphics_memory().unwrap();
    assert_eq!(list.window, 0);
    assert!(list.pieces.is_empty());
    assert_eq!(list.unavailable.as_deref(), Some(DEVICE_REFUSED));
    let refusal = client
        .grow_graphics_memory(0, GRANULE)
        .unwrap()
        .expect_err("no window, so the copy path");
    assert!(!refusal.cap_reached && !refusal.commit_refused);
    assert!(
        refusal.detail.contains(DEVICE_REFUSED),
        "{}",
        refusal.detail
    );
    session.stop();
}

/// A VM whose host refused the graphics memory device this boot, so its graphics memory goes
/// through fixed regions made for `window` instead.
struct FixedRegionsLauncher {
    window: DataWindow,
}

const FIXED_INSTEAD: &str = "Android did not start with the device it comes through (refused); \
                             host-visible graphics memory goes through shared memory of a fixed \
                             size instead";

impl dsa_host_core::session::GuestLauncher for FixedRegionsLauncher {
    fn start(&mut self, _: &dsa_protocol::auth::BootSecret) -> Result<(), String> {
        Ok(())
    }
    fn stop(&mut self, _: std::time::Duration) -> Result<(), String> {
        Ok(())
    }
    fn vm_id(&self) -> Option<String> {
        Some("a3c1e2f0-0000-4000-8000-000000000002".into())
    }
    fn graphics_memory_unavailable(&self) -> Option<String> {
        Some(FIXED_INSTEAD.into())
    }
    fn fixed_graphics_memory(&self) -> Option<DataWindow> {
        Some(self.window)
    }
}

/// What the renderer lists for a VM whose graphics memory goes through fixed regions made for
/// `window`, once the VM runs.
fn listed_with_fixed_regions(window: DataWindow) -> dsa_host_core::host_api::GraphicsMemoryList {
    use dsa_host_core::handshake::ControlHandshake;
    use dsa_host_core::host_api::{HostApiClient, PerUser, UserAndroid};
    use dsa_host_core::host_api_conformance::RunningService;
    use dsa_host_core::session::{Session, SessionConfig};
    use std::time::{Duration, Instant};
    const WAIT: Duration = Duration::from_secs(10);

    let (control, _guest) = dsa_transport::memory::pair();
    let session = Arc::new(Session::new(
        FixedRegionsLauncher { window },
        Box::new(control),
        ControlHandshake::new("dsa-host test", WAIT),
        SessionConfig {
            connect_timeout: WAIT,
            stop_timeout: WAIT,
            ..SessionConfig::default()
        },
    ));
    let android = session.clone();
    let (listener, mut connector) = dsa_transport::local::pair();
    let _service = RunningService::start(
        Box::new(listener),
        Arc::new(PerUser::new(move |_: &str| {
            Ok(android.clone() as Arc<dyn UserAndroid>)
        })),
    );
    // The session rings at each change of its state, the VM's ID among them.
    let changed = dsa_host_core::queue::Bell::new();
    session.ring_on_change(&changed);
    session.start();
    let deadline = Instant::now() + WAIT;
    let mut seen = 0;
    while session.vm_id().is_none() {
        assert!(Instant::now() < deadline, "the VM never ran");
        changed.wait_until(&mut seen, Some(deadline));
    }
    changed.close();
    assert!(session.graphics_memory().is_none());
    assert_eq!(session.fixed_graphics_memory(), Some(window));
    let mut client = HostApiClient::connect(&mut connector, "test", WAIT).unwrap();
    let list = client.list_graphics_memory().unwrap();
    session.stop();
    list
}

// With fixed regions the renderer hands the data region out itself, without asking the service,
// so it must know the cap to refuse a grant past it for the cap. The service listed nothing for a
// VM without the device's window, so the renderer took the cap for 0 and logged a refusal at the
// end of the region as "no free range" (83a9ffcde, #1264).
#[test]
fn pr7_with_fixed_regions_the_renderer_is_told_the_cap_the_settings_set() {
    let capped = data_window(Some(768), 32 * GIB).unwrap();
    let list = listed_with_fixed_regions(capped);
    assert_eq!(list.cap, 768 * MIB);
    // No window and no piece the service backs: the regions are the VM's, not pieces of it.
    assert_eq!(list.window, 0);
    assert!(list.pieces.is_empty() && list.table_units.is_empty());
    assert_eq!(list.unavailable.as_deref(), Some(FIXED_INSTEAD));
    // A cap that is not whole granules is told as the service keeps it, in whole granules.
    let odd = data_window(Some(100), 32 * GIB).unwrap();
    assert_eq!(listed_with_fixed_regions(odd).cap, odd.cap_bytes.unwrap());
    // A cap past what the fixed data region can be is still the cap the renderer keeps to: the
    // region, not the cap, then refuses what does not fit in it.
    let large = data_window(Some(4096), 32 * GIB).unwrap();
    assert_eq!(listed_with_fixed_regions(large).cap, 4096 * MIB);
    // No cap: none is told.
    assert_eq!(listed_with_fixed_regions(no_cap(32 * GIB)).cap, 0);
}

// Hyper-V's virtual PCI bus (vmvpci.dll 10.0.26100.9818) ends the VM's worker process when the
// guest turns the device's memory space on while the device host has a range in its bars: it
// lays every range over every bar before it marks the bars as decoding, finds none of them, and
// fails fast (virtualdevice.cpp line 830). So a range is in the bars only while the guest has
// the memory space on, and every one leaves them the moment it goes off.

#[test]
fn pr7_no_range_is_in_the_bars_while_the_guest_has_the_memory_space_off() {
    let host = FakeHost::default();
    let mut pieces = GraphicsPieces::with_decoding(no_cap(32 * GIB), host.clone(), false);
    assert!(!pieces.decoding());
    // Before the guest turns the memory space on, nothing is made and nothing is placed: the
    // guest could not reach it, and a range there would end the VM's worker.
    let refused = pieces.grow(0, 16 * MIB).expect_err("off: refused");
    assert!(
        refused.text().contains("memory space"),
        "{}",
        refused.text()
    );
    assert!(matches!(pieces.grow_table(1), Err(PieceRefusal::Failed(_))));
    assert!(host.calls().is_empty());
    assert!(host.bar_calls().is_empty());
    // The guest turns it on: still nothing is placed from inside that report.
    assert!(pieces.set_decoding(true).is_empty());
    assert!(host.bar_calls().is_empty());
    // The next request places the first unit, then its own piece.
    pieces.grow(0, 16 * MIB).unwrap();
    assert_eq!(
        host.bar_calls(),
        vec!["place first unit", "place piece 0x0 0x1000000"]
    );
    pieces.grow_table(1).unwrap();
    assert_eq!(host.bar_calls(), vec!["place table 1"]);
    // Nothing is placed twice.
    pieces.place_pending();
    pieces.grow(16 * MIB, 16 * MIB).unwrap();
    assert_eq!(host.bar_calls(), vec!["place piece 0x1000000 0x1000000"]);
}

#[test]
fn pr7_the_memory_space_going_off_takes_every_range_out_and_on_again_puts_them_back() {
    let host = FakeHost::default();
    let mut pieces = GraphicsPieces::with_decoding(no_cap(32 * GIB), host.clone(), false);
    pieces.set_decoding(true);
    pieces.grow(0, 16 * MIB).unwrap();
    pieces.grow_table(1).unwrap();
    pieces.grow(64 * MIB, 32 * MIB).unwrap();
    host.bar_calls();
    let committed = host.committed();
    // Off: every range leaves the bars at once, but the memory and the grants stay.
    assert!(pieces.set_decoding(false).is_empty());
    let mut taken_out = host.bar_calls();
    taken_out.sort();
    assert_eq!(
        taken_out,
        vec![
            "unplace first unit",
            "unplace piece 0x0 0x1000000",
            "unplace piece 0x4000000 0x2000000",
            "unplace table 1",
        ]
    );
    assert!(pieces.placed().is_empty());
    assert_eq!(host.committed(), committed);
    assert_eq!(pieces.pieces().len(), 2);
    assert_eq!(pieces.table_units(), 2);
    // A piece let go while off leaves no range to take out, only its memory.
    assert!(pieces.shrink(64 * MIB));
    assert!(host.bar_calls().is_empty());
    assert_eq!(host.committed(), committed - 32 * MIB);
    // On again: the next request puts back what is left, then its own piece.
    pieces.set_decoding(true);
    assert!(host.bar_calls().is_empty());
    pieces.grow(128 * MIB, 16 * MIB).unwrap();
    assert_eq!(
        host.bar_calls(),
        vec![
            "place first unit",
            "place table 1",
            "place piece 0x0 0x1000000",
            "place piece 0x8000000 0x1000000",
        ]
    );
    // The VM stops: everything leaves the bars, then goes back to the host.
    pieces.clear();
    assert_eq!(host.committed(), 0);
    assert!(pieces.placed().is_empty());
}

#[test]
fn pr7_a_range_the_vm_would_not_let_go_is_never_placed_over() {
    let host = FakeHost::keeping_ranges();
    let mut pieces = GraphicsPieces::new(no_cap(32 * GIB), host.clone());
    pieces.grow(0, 16 * MIB).unwrap();
    host.bar_calls();
    // The guest let go of it, but the VM keeps the range: its memory stays with it.
    assert!(pieces.shrink(0));
    assert_eq!(host.bar_calls(), vec!["unplace piece 0x0 0x1000000"]);
    assert_eq!(host.committed(), 16 * MIB);
    // A new range over it would be one the VM cannot place (it ends its worker): refused.
    assert_eq!(pieces.grow(0, 16 * MIB), Err(PieceRefusal::Overlaps));
    assert_eq!(pieces.grow(8 * MIB, 16 * MIB), Err(PieceRefusal::Overlaps));
    assert!(host.bar_calls().is_empty());
    // Beside it is fine.
    pieces.grow(16 * MIB, 16 * MIB).unwrap();
    assert_eq!(host.bar_calls(), vec!["place piece 0x1000000 0x1000000"]);
    // The same for the memory space going off: a range that stays is not placed again.
    assert_eq!(
        pieces.set_decoding(false),
        vec![
            BarRange::FirstUnit,
            BarRange::Piece {
                offset: 16 * MIB,
                length: 16 * MIB
            }
        ]
    );
    pieces.set_decoding(true);
    host.bar_calls();
    pieces.grow(64 * MIB, 16 * MIB).unwrap();
    assert_eq!(host.bar_calls(), vec!["place piece 0x4000000 0x1000000"]);
}

#[test]
fn pr7_the_command_register_says_when_the_bars_decode() {
    let mut config = ConfigSpace::new(&no_cap(32 * GIB));
    assert!(!config.memory_enabled());
    // pci_enable_device: a 16-bit write of the command register with the memory bit.
    config.write(0x04, 0x0002);
    assert!(config.memory_enabled());
    // A 16-bit write to the status register, two bytes on, leaves the command as it was.
    config.write(0x06, 0xFFFF);
    assert!(config.memory_enabled());
    assert_eq!(config.read(0x04) & 0xFFFF, 0x0002);
    // A byte write to the command register's upper byte leaves its memory bit too.
    config.write(0x05, 0x01);
    assert!(config.memory_enabled());
    // pci_disable_device clears it.
    config.write(0x04, 0x0000);
    assert!(!config.memory_enabled());
    config.write(0x04, 0x0006);
    assert!(config.memory_enabled());
}
