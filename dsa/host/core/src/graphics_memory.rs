//! The graphics memory the host shares with the guest: what the service makes for it, and the
//! rule by which it grows and shrinks, before the renderer hands it out.
//!
//! Three parts, laid out the same on every host (the renderer's allocator and the guest
//! kernel's driver keep the rest of the layout, `dsa/graphics/include/dsa_graphics_memory.h`, and
//! a test keeps the constants here in step with that header):
//!
//! - the grants table, which the guest may only read: a header, then one entry for each grant
//!   the renderer may give out. An entry names where its grant lies in the data window, how
//!   long it is and its key.
//! - the release slots, which the guest writes: one u64 for each entry, where the guest's
//!   kernel says it bound or let go of that entry's grant.
//!
//! The table and the slots follow use too, a unit of [`UNIT_SLOTS`] entries at a time
//! ([`TABLE_UNIT_BYTES`]: the unit's part of the table, then its part of the slots, in one
//! piece of memory). The first unit is there from the start, since it holds the header; the
//! renderer asks for the next when every entry is in use ([`GraphicsPieces::grow_table`]) and
//! lets the last go once none of its entries is ([`GraphicsPieces::shrink_table`]). The table
//! can hold as many grants as the window can, each of a granule ([`table_units_max`]), so an
//! allocation never finds the table full while the window has room.
//! - the data window, where Vulkan host-visible memory and gralloc buffers' staging copies
//!   live. Only the parts a grant covers are backed by memory: each grant is a piece of its
//!   own, made when the renderer needs it and dropped when the guest has let go of it, so the
//!   memory and its commit follow use.
//!
//! The window is a range of guest physical addresses, which costs nothing until a piece backs
//! part of it. It has no size limit of its own: unless the user's settings set a cap, it is as
//! large as the host's memory ([`data_window`]), so a piece is refused only when the host has no
//! memory to commit for it ([`PieceRefusal::CommitRefused`]) or when it would pass the cap the
//! user chose ([`PieceRefusal::CapReached`]).
//!
//! Nothing here runs on its own: a piece is made only on the renderer's request
//! ([`GraphicsPieces::grow`]) and dropped only on its request ([`GraphicsPieces::shrink`]), which
//! the renderer makes when an allocation needs memory and when the guest's kernel says it let a
//! grant go. The platform adapter ([`PieceMapper`]) makes and drops what backs a piece.
//!
//! On Windows the three parts are the bars of a PCI device the service gives the VM
//! ([`ConfigSpace`]); a host that names fixed regions on the control channel instead
//! (`GuestSharedMemory`, named [`GRANTS_NAME`] and [`DATA_NAME`]) puts the release slots at the
//! start of the data region ([`kernel_parameter`]).

use std::collections::BTreeMap;

/// The name the grants table goes by in `GuestSharedMemory`.
pub const GRANTS_NAME: &str = "graphics_grants";

/// The name the data region goes by in `GuestSharedMemory`.
pub const DATA_NAME: &str = "graphics_memory";

/// The unit the data window is handed out in.
pub const GRANULE: u64 = 64 * 1024;

/// The first eight bytes of the grants table. The 3 says the table and the slots grow by units,
/// entry `n` at `(n + 1) * 64` of the table and its slot at `(n + 1) * 8` of the slots.
pub const GRANTS_MAGIC: [u8; 8] = *b"DSAGRNT3";

/// The table's header, then the entries of [`GRANT_ENTRY_BYTES`], the first right after it.
pub const GRANTS_HEADER_BYTES: u64 = 64;
pub const GRANT_ENTRY_BYTES: u64 = 64;

/// A release slot: one u64 for each entry, the first u64 of the slots unused, so entry `n`'s
/// slot lies in the same unit as the entry.
pub const RELEASE_SLOT_ENTRY_BYTES: u64 = 8;

/// The entries a unit of the table holds room for: the first unit's first room is the header.
pub const UNIT_SLOTS: u64 = 8192;

/// A unit's part of the table, and of the release slots: whole granules, so each maps into its
/// bar on its own.
pub const UNIT_TABLE_BYTES: u64 = UNIT_SLOTS * GRANT_ENTRY_BYTES;
pub const UNIT_SLOT_BYTES: u64 = UNIT_SLOTS * RELEASE_SLOT_ENTRY_BYTES;

/// The memory of a unit: its part of the table, then its part of the slots.
pub const TABLE_UNIT_BYTES: u64 = UNIT_TABLE_BYTES + UNIT_SLOT_BYTES;

/// The grants `units` units of the table hold: every room but the header's.
pub fn table_slots(units: u64) -> u64 {
    (units * UNIT_SLOTS).saturating_sub(1)
}

/// The unit of the table that holds entry `slot` and its release slot.
pub fn table_unit_of(slot: u64) -> u64 {
    (slot + 1) / UNIT_SLOTS
}

/// The most units the table of `window` may grow to: room for as many grants as the window
/// holds when each is one granule, the smallest a grant is. So the table is never what refuses
/// a grant while the window has room.
pub fn table_units_max(window: &DataWindow) -> u64 {
    window.window_bytes / GRANULE / UNIT_SLOTS + 1
}

/// The size of the bar the table of `window` lies in, and of the slots' bar: a power of two,
/// as a PCI bar is, with room for [`table_units_max`] units. Address space only: a unit is
/// backed only while it is in use.
pub fn grants_bar_bytes(window: &DataWindow) -> u64 {
    (table_units_max(window) * UNIT_TABLE_BYTES).next_power_of_two()
}

pub fn slots_bar_bytes(window: &DataWindow) -> u64 {
    (table_units_max(window) * UNIT_SLOT_BYTES).next_power_of_two()
}

/// The header's fields, as little-endian u64s at these offsets after the magic.
pub const GRANTS_REGION_ID_AT: usize = 8;
pub const GRANTS_DATA_LENGTH_AT: usize = 16;
pub const GRANTS_GRANULE_AT: usize = 24;
/// Where the data window starts after the release slots: 0 when they have a bar of their own.
pub const GRANTS_ACK_BYTES_AT: usize = 32;
pub const GRANTS_GENERATION_AT: usize = 40;
pub const GRANTS_NEXT_SEQ_AT: usize = 48;
/// How many entries the table holds now ([`table_slots`] of the units backed): the renderer
/// writes it as the table grows and shrinks, and the guest reads no entry past it.
pub const GRANTS_SLOTS_AT: usize = 56;

/// The smallest window worth making: one 16 MiB block, the unit a guest driver allocates
/// host-visible memory in.
pub const MIN_WINDOW_BYTES: u64 = 16 * 1024 * 1024;

/// The window when the user set no cap and the host's memory is unknown.
pub const FALLBACK_WINDOW_BYTES: u64 = 16 * 1024 * 1024 * 1024;

/// The data window a VM gets, and the cap the user's settings put on what is backed in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataWindow {
    /// The window's size: a power of two, since a PCI bar is one.
    pub window_bytes: u64,
    /// What may be backed at once, when the user set a cap; `None` for no cap but the host's
    /// memory.
    pub cap_bytes: Option<u64>,
}

/// The data window for a setting of `mb` MiB on a host with `host_memory_bytes` of physical
/// memory (0 when unknown). `None` when the setting turns it off (0) or is too small to hold
/// one block. `None` for `mb` is no cap: the window is as large as the host's memory, so the
/// guest's graphics memory can grow until the host has none left.
pub fn data_window(mb: Option<u64>, host_memory_bytes: u64) -> Option<DataWindow> {
    match mb {
        Some(0) => None,
        Some(mb) => {
            let cap = mb.checked_mul(1024 * 1024)?;
            if cap < MIN_WINDOW_BYTES {
                return None;
            }
            let cap = cap.div_ceil(GRANULE) * GRANULE;
            Some(DataWindow {
                window_bytes: cap.checked_next_power_of_two()?,
                cap_bytes: Some(cap),
            })
        }
        None => {
            let host = if host_memory_bytes == 0 {
                FALLBACK_WINDOW_BYTES
            } else {
                host_memory_bytes
            };
            Some(DataWindow {
                window_bytes: host.max(MIN_WINDOW_BYTES).checked_next_power_of_two()?,
                cap_bytes: None,
            })
        }
    }
}

/// The room the VM's high MMIO window needs for the device's bars, in MiB: twice each bar, so
/// a range aligned to its size always fits wherever the bar lands.
pub fn high_mmio_gap_mb(window: &DataWindow) -> u64 {
    let bars = 2 * (window.window_bytes + grants_bar_bytes(window) + slots_bar_bytes(window));
    bars.div_ceil(1024 * 1024)
}

/// Writes the grants table's header into `table` (the start of the first unit, zero after the
/// header) for a data window of `data_len` whose release slots take its first `ack_bytes`,
/// with the id `id`, and the entries of one unit. False when `table` is too short.
pub fn write_grants_header(table: &mut [u8], id: u64, data_len: u64, ack_bytes: u64) -> bool {
    if (table.len() as u64) < GRANTS_HEADER_BYTES {
        return false;
    }
    table[..8].copy_from_slice(&GRANTS_MAGIC);
    let fields = [id, data_len, GRANULE, ack_bytes, 0, 1, table_slots(1)];
    for (i, value) in fields.iter().enumerate() {
        let at = 8 + i * 8;
        table[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }
    true
}

/// The release slots at the start of a fixed data region, which are never granted: two units'
/// worth, as the guest kernel reads them there.
pub const FIXED_SLOT_BYTES: u64 = 2 * UNIT_SLOT_BYTES;

/// The units of the table a fixed grants region holds, all of them there from the start: as
/// many as the slots at the start of the data region have room for.
pub const FIXED_TABLE_UNITS: u64 = 2;

/// The granularity a VM's shared memory region is made in.
pub const SHARED_REGION_GRANULARITY: u64 = 2 * 1024 * 1024;

/// A fixed data region's size when the settings set no cap: the size the region had before the
/// window grew and shrank with use.
pub const FIXED_DEFAULT_DATA_BYTES: u64 = 512 * 1024 * 1024;

/// The largest fixed data region: the largest whole number of shared region units whose table
/// needs no more than [`FIXED_TABLE_UNITS`] units ([`table_units_max`]).
pub const FIXED_MAX_DATA_BYTES: u64 =
    FIXED_TABLE_UNITS * UNIT_SLOTS * GRANULE - SHARED_REGION_GRANULARITY;

/// The sizes of the two regions of a host that names fixed regions (`GuestSharedMemory`
/// [`GRANTS_NAME`] and [`DATA_NAME`]): the grants table, which the guest only reads, and the data
/// region, which starts with the release slots ([`FIXED_SLOT_BYTES`]). Both are reserved whole
/// and committed only where used: the table's units and the slots from the start, each grant's
/// pages before its key is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixedRegions {
    /// The grants region's size, in whole shared region units.
    pub grants_bytes: u64,
    /// The part of the grants region the table's units take, committed from the start.
    pub table_bytes: u64,
    /// The data region's size, in whole shared region units.
    pub data_bytes: u64,
}

/// The fixed regions that carry the graphics memory of `window` on a host that cannot give it as
/// a device that grows and shrinks: the cap the user set, or [`FIXED_DEFAULT_DATA_BYTES`] with
/// none, in whole shared region units, and no larger than [`FIXED_MAX_DATA_BYTES`], the most the
/// guest kernel's two units of release slots cover.
pub fn fixed_regions(window: &DataWindow) -> FixedRegions {
    let wanted = window.cap_bytes.unwrap_or(FIXED_DEFAULT_DATA_BYTES);
    let data_bytes = wanted
        .div_ceil(SHARED_REGION_GRANULARITY)
        .saturating_mul(SHARED_REGION_GRANULARITY)
        .min(FIXED_MAX_DATA_BYTES);
    let table_bytes = FIXED_TABLE_UNITS * UNIT_TABLE_BYTES;
    FixedRegions {
        grants_bytes: table_bytes.div_ceil(SHARED_REGION_GRANULARITY) * SHARED_REGION_GRANULARITY,
        table_bytes,
        data_bytes,
    }
}

/// The value `vendor.dsa.graphics_memory` and the kernel's parameter take once both regions of
/// a host that names fixed regions are known: `0x<grants address>,<grants length>,0x<data
/// address>,<data length>`, the addresses as the host reported them. The release slots are
/// then the data region's first bytes, as many as the header's ack bytes say.
pub fn kernel_parameter(grants: (u64, u64), data: (u64, u64)) -> Option<String> {
    if grants.0 == 0 || grants.1 == 0 || data.0 == 0 || data.1 == 0 {
        return None;
    }
    Some(format!(
        "{:#x},{},{:#x},{}",
        grants.0, grants.1, data.0, data.1
    ))
}

/// The PCI identity of the device that carries the graphics memory on a host that gives it as
/// a PCI device (Windows): the guest kernel's driver binds to exactly these four values. The
/// device ID is outside every range the virtio specification uses, so no virtio driver takes
/// it.
pub const PCI_VENDOR_ID: u16 = 0x1af4;
pub const PCI_DEVICE_ID: u16 = 0x10fd;
pub const PCI_SUBSYSTEM_VENDOR_ID: u16 = 0x1af4;
pub const PCI_SUBSYSTEM_ID: u16 = 0x4447;
/// "Memory controller, other".
pub const PCI_CLASS: u8 = 0x05;
pub const PCI_SUBCLASS: u8 = 0x80;

/// The device's bars, each 64 bits wide: the grants table (read only to the guest), the
/// release slots, and the data window (prefetchable).
pub const BAR_GRANTS: usize = 0;
pub const BAR_SLOTS: usize = 2;
pub const BAR_DATA: usize = 4;

/// The device's PCI configuration space: a type 0 header with three 64-bit memory bars and
/// nothing else, as the guest's PCI code reads and writes it. The bars' sizes come from the
/// data window; what the guest writes to a bar it reads back masked to that size, which is how
/// it learns the size and places the bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigSpace {
    sizes: [u64; 3],
    bars: [u64; 3],
    command: u16,
    interrupt_line: u8,
}

impl ConfigSpace {
    pub fn new(window: &DataWindow) -> ConfigSpace {
        ConfigSpace {
            sizes: [
                grants_bar_bytes(window),
                slots_bar_bytes(window),
                window.window_bytes,
            ],
            bars: [0; 3],
            command: 0,
            interrupt_line: 0,
        }
    }

    /// The size of the bar `bar` ([`BAR_GRANTS`], [`BAR_SLOTS`] or [`BAR_DATA`]).
    pub fn bar_size(&self, bar: usize) -> u64 {
        self.sizes[bar / 2]
    }

    /// Where the guest placed the bar `bar`, or 0 before it has.
    pub fn bar_address(&self, bar: usize) -> u64 {
        self.bars[bar / 2]
    }

    /// The low bits of each bar: memory, 64 bits wide, and prefetchable for the data window.
    fn bar_flags(index: usize) -> u64 {
        if index == BAR_DATA / 2 {
            0xC
        } else {
            0x4
        }
    }

    /// What each bar register reads after the guest wrote all ones to it: the hypervisor hands
    /// these to the guest as the device's probed bars.
    pub fn probed_bars(&self) -> [u32; 6] {
        let mut probed = [0u32; 6];
        for (index, size) in self.sizes.iter().enumerate() {
            let mask = !(size - 1) | Self::bar_flags(index);
            probed[index * 2] = mask as u32;
            probed[index * 2 + 1] = (mask >> 32) as u32;
        }
        probed
    }

    /// The 32-bit register at `offset` (a multiple of 4; anything else reads as 0).
    pub fn read(&self, offset: u32) -> u32 {
        match offset {
            0x00 => u32::from(PCI_VENDOR_ID) | (u32::from(PCI_DEVICE_ID) << 16),
            // No capabilities list, no interrupts: the status reads 0.
            0x04 => u32::from(self.command),
            0x08 => (u32::from(PCI_CLASS) << 24) | (u32::from(PCI_SUBCLASS) << 16) | 1,
            0x0C => 0,
            0x10..=0x24 => {
                let register = ((offset - 0x10) / 4) as usize;
                let (index, high) = (register / 2, register % 2 == 1);
                let value = self.bars[index] | Self::bar_flags(index);
                if high {
                    (value >> 32) as u32
                } else {
                    value as u32
                }
            }
            0x2C => u32::from(PCI_SUBSYSTEM_VENDOR_ID) | (u32::from(PCI_SUBSYSTEM_ID) << 16),
            0x3C => u32::from(self.interrupt_line),
            _ => 0,
        }
    }

    /// The guest writes `value` to the 32-bit register at `offset`. Only the command register,
    /// the bars and the interrupt line take writes; the rest is read only.
    pub fn write(&mut self, offset: u32, value: u32) {
        match offset {
            0x04 => self.command = (value & 0x0006) as u16,
            0x10..=0x24 => {
                let register = ((offset - 0x10) / 4) as usize;
                let (index, high) = (register / 2, register % 2 == 1);
                let mask = !(self.sizes[index] - 1);
                let bar = if high {
                    (self.bars[index] & 0xFFFF_FFFF) | (u64::from(value) << 32)
                } else {
                    (self.bars[index] & !0xFFFF_FFFF) | u64::from(value)
                };
                self.bars[index] = bar & mask;
            }
            0x3C => self.interrupt_line = value as u8,
            _ => {}
        }
    }
}

/// Why a piece was not made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PieceRefusal {
    /// The offset or length is not whole granules, or lies outside the window.
    Outside,
    /// It overlaps a piece there already.
    Overlaps,
    /// It would pass the cap the user's settings set.
    CapReached,
    /// The host would not commit the memory: its commit limit is reached.
    CommitRefused(String),
    /// The platform could not back it for another reason, which the text says.
    Failed(String),
    /// There is no window: the VM runs without it, or has stopped.
    NoWindow,
}

impl PieceRefusal {
    /// The words the renderer's log gives the refusal.
    pub fn text(&self) -> String {
        match self {
            PieceRefusal::Outside => "the piece lies outside the graphics memory window".into(),
            PieceRefusal::Overlaps => "the piece overlaps one there already".into(),
            PieceRefusal::CapReached => {
                "the graphics memory has reached the cap set in the settings".into()
            }
            PieceRefusal::CommitRefused(why) => {
                format!(
                    "the host would not commit more memory (its commit limit is reached: {why})"
                )
            }
            PieceRefusal::Failed(why) => format!("the piece could not be made: {why}"),
            PieceRefusal::NoWindow => "this VM has no graphics memory window".into(),
        }
    }
}

/// What a platform does to back a piece of the data window and to drop it again. A piece is
/// committed whole when it is made, so the guest never touches a page that is not; dropping it
/// gives both its pages and its commit back to the host.
pub trait PieceMapper: Send {
    /// Backs `length` bytes at `offset` of the window with new memory that reads as zeros, and
    /// returns the name the renderer opens it by.
    fn map(&mut self, offset: u64, length: u64) -> Result<String, PieceRefusal>;
    /// Drops the piece at `offset` that [`PieceMapper::map`] made.
    fn unmap(&mut self, offset: u64, length: u64);
    /// Backs the unit `unit` of the table and the slots ([`TABLE_UNIT_BYTES`]) with new memory
    /// that reads as zeros, its table part at `unit * UNIT_TABLE_BYTES` of the table's bar and
    /// its slots part at `unit * UNIT_SLOT_BYTES` of the slots' bar, and returns the name the
    /// renderer opens it by. Never the first unit, which is there for as long as the VM runs.
    fn map_table(&mut self, unit: u64) -> Result<String, PieceRefusal>;
    /// Drops the unit `unit` that [`PieceMapper::map_table`] made.
    fn unmap_table(&mut self, unit: u64);
}

/// A piece of the data window that is backed by memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub offset: u64,
    pub length: u64,
    /// What the renderer opens it by.
    pub name: String,
}

/// The pieces of one VM's data window: made on the renderer's request, dropped on its request,
/// and all dropped with the VM.
pub struct GraphicsPieces<M: PieceMapper> {
    window: DataWindow,
    mapper: M,
    pieces: BTreeMap<u64, Piece>,
    backed: u64,
    /// The units of the table past the first, in order, by the names they open by.
    table_units: Vec<String>,
}

impl<M: PieceMapper> GraphicsPieces<M> {
    pub fn new(window: DataWindow, mapper: M) -> GraphicsPieces<M> {
        GraphicsPieces {
            window,
            mapper,
            pieces: BTreeMap::new(),
            backed: 0,
            table_units: Vec::new(),
        }
    }

    /// How many units of the table are backed now, the first among them.
    pub fn table_units(&self) -> u64 {
        1 + self.table_units.len() as u64
    }

    /// The units of the table past the first, in order: each [`Piece`]'s offset is its unit.
    pub fn table_pieces(&self) -> Vec<Piece> {
        self.table_units
            .iter()
            .enumerate()
            .map(|(index, name)| Piece {
                offset: index as u64 + 1,
                length: TABLE_UNIT_BYTES,
                name: name.clone(),
            })
            .collect()
    }

    /// The bytes the units past the first back now.
    pub fn table_bytes(&self) -> u64 {
        self.table_units.len() as u64 * TABLE_UNIT_BYTES
    }

    /// Backs the unit `unit` of the table, the one after the last backed, for an allocation
    /// that found every entry in use. The table grows only at its end, so the guest reads the
    /// entries below the count in the header and nothing past it.
    pub fn grow_table(&mut self, unit: u64) -> Result<Piece, PieceRefusal> {
        if unit != self.table_units() || unit >= table_units_max(&self.window) {
            return Err(PieceRefusal::Outside);
        }
        let name = self.mapper.map_table(unit)?;
        self.table_units.push(name.clone());
        Ok(Piece {
            offset: unit,
            length: TABLE_UNIT_BYTES,
            name,
        })
    }

    /// Drops the unit `unit`, the last backed, once none of its entries is in use. False when
    /// it is not the last, or is the first.
    pub fn shrink_table(&mut self, unit: u64) -> bool {
        if unit == 0 || unit + 1 != self.table_units() {
            return false;
        }
        self.table_units.pop();
        self.mapper.unmap_table(unit);
        true
    }

    pub fn window(&self) -> DataWindow {
        self.window
    }

    /// The bytes backed now.
    pub fn backed_bytes(&self) -> u64 {
        self.backed
    }

    /// The pieces backed now, by offset.
    pub fn pieces(&self) -> Vec<Piece> {
        self.pieces.values().cloned().collect()
    }

    pub fn mapper(&self) -> &M {
        &self.mapper
    }

    pub fn mapper_mut(&mut self) -> &mut M {
        &mut self.mapper
    }

    /// Backs `length` bytes at `offset`, for a grant the renderer is about to give out.
    pub fn grow(&mut self, offset: u64, length: u64) -> Result<Piece, PieceRefusal> {
        if length == 0
            || offset % GRANULE != 0
            || length % GRANULE != 0
            || offset
                .checked_add(length)
                .is_none_or(|end| end > self.window.window_bytes)
        {
            return Err(PieceRefusal::Outside);
        }
        let end = offset + length;
        let before = self.pieces.range(..end).next_back();
        if before.is_some_and(|(_, piece)| piece.offset + piece.length > offset) {
            return Err(PieceRefusal::Overlaps);
        }
        if let Some(cap) = self.window.cap_bytes {
            if self.backed + length > cap {
                return Err(PieceRefusal::CapReached);
            }
        }
        let name = self.mapper.map(offset, length)?;
        let piece = Piece {
            offset,
            length,
            name,
        };
        self.pieces.insert(offset, piece.clone());
        self.backed += length;
        Ok(piece)
    }

    /// Drops the piece at `offset`, once the guest has let go of its grant. False when there is
    /// none there.
    pub fn shrink(&mut self, offset: u64) -> bool {
        let Some(piece) = self.pieces.remove(&offset) else {
            return false;
        };
        self.mapper.unmap(piece.offset, piece.length);
        self.backed -= piece.length;
        true
    }

    /// Drops every piece and every unit of the table past the first: the VM has stopped.
    pub fn clear(&mut self) {
        let offsets: Vec<u64> = self.pieces.keys().copied().collect();
        for offset in offsets {
            self.shrink(offset);
        }
        while self.shrink_table(self.table_units() - 1) {}
    }
}

/// The service's side of a VM's graphics memory, as the local API reaches it: the renderer asks
/// for a piece, lets one go, or asks which there are when it starts again.
pub trait GraphicsMemoryHost: Send + Sync {
    fn grow(&self, offset: u64, length: u64) -> Result<Piece, PieceRefusal>;
    fn shrink(&self, offset: u64) -> bool;
    fn pieces(&self) -> Vec<Piece>;
    fn window(&self) -> DataWindow;
    /// Backs the next unit of the table (see [`GraphicsPieces::grow_table`]).
    fn grow_table(&self, unit: u64) -> Result<Piece, PieceRefusal>;
    /// Drops the last unit of the table (see [`GraphicsPieces::shrink_table`]).
    fn shrink_table(&self, unit: u64) -> bool;
    /// The units of the table backed now past the first (see [`GraphicsPieces::table_pieces`]).
    fn table_pieces(&self) -> Vec<Piece>;
}

impl<M: PieceMapper> GraphicsMemoryHost for std::sync::Mutex<GraphicsPieces<M>> {
    fn grow(&self, offset: u64, length: u64) -> Result<Piece, PieceRefusal> {
        self.lock()
            .unwrap_or_else(|e| e.into_inner())
            .grow(offset, length)
    }
    fn shrink(&self, offset: u64) -> bool {
        self.lock()
            .unwrap_or_else(|e| e.into_inner())
            .shrink(offset)
    }
    fn pieces(&self) -> Vec<Piece> {
        self.lock().unwrap_or_else(|e| e.into_inner()).pieces()
    }
    fn window(&self) -> DataWindow {
        self.lock().unwrap_or_else(|e| e.into_inner()).window()
    }
    fn grow_table(&self, unit: u64) -> Result<Piece, PieceRefusal> {
        self.lock()
            .unwrap_or_else(|e| e.into_inner())
            .grow_table(unit)
    }
    fn shrink_table(&self, unit: u64) -> bool {
        self.lock()
            .unwrap_or_else(|e| e.into_inner())
            .shrink_table(unit)
    }
    fn table_pieces(&self) -> Vec<Piece> {
        self.lock()
            .unwrap_or_else(|e| e.into_inner())
            .table_pieces()
    }
}
