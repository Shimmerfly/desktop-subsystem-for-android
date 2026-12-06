//! The graphics memory the host shares with the guest: what the service makes for it, and the
//! rule by which it grows and shrinks, before the renderer hands it out.
//!
//! Three parts, laid out the same on every host (the renderer's allocator and the guest
//! kernel's driver keep the rest of the layout, `dsa/graphics/include/dsa_graphics_memory.h`, and
//! a test keeps the constants here in step with that header):
//!
//! - the grants table, which the guest may only read: a header, then [`GRANT_SLOTS`] entries,
//!   one for each grant the renderer gives out. An entry names where its grant lies in the data
//!   window, how long it is and its key.
//! - the release slots, which the guest writes: one u64 for each entry, where the guest's
//!   kernel says it bound or let go of that entry's grant.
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

/// The first eight bytes of the grants table. The 2 says entries are by grant, not by granule.
pub const GRANTS_MAGIC: [u8; 8] = *b"DSAGRNT2";

/// The table's header, then [`GRANT_SLOTS`] entries of [`GRANT_ENTRY_BYTES`].
pub const GRANTS_HEADER_BYTES: u64 = 64;
pub const GRANT_ENTRY_BYTES: u64 = 64;

/// How many grants may be out at once: the table is then exactly 1 MiB. A guest driver takes
/// host-visible memory in blocks of 16 MiB and more, so this is far more grants than an app
/// makes.
pub const GRANT_SLOTS: u64 = 16383;

/// The grants table's size.
pub const GRANTS_TABLE_BYTES: u64 = GRANTS_HEADER_BYTES + GRANT_SLOTS * GRANT_ENTRY_BYTES;

/// The release slots' size: a u64 for each entry, in whole granules.
pub const RELEASE_SLOT_BYTES: u64 = (GRANT_SLOTS * 8).div_ceil(GRANULE) * GRANULE;

/// The header's fields, as little-endian u64s at these offsets after the magic.
pub const GRANTS_REGION_ID_AT: usize = 8;
pub const GRANTS_DATA_LENGTH_AT: usize = 16;
pub const GRANTS_GRANULE_AT: usize = 24;
/// Where the data window starts after the release slots: 0 when they have a bar of their own.
pub const GRANTS_ACK_BYTES_AT: usize = 32;
pub const GRANTS_GENERATION_AT: usize = 40;
pub const GRANTS_NEXT_SEQ_AT: usize = 48;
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

/// The room the VM's high MMIO window needs for the device's bars, in MiB: twice the data
/// window, so a range aligned to its size always fits wherever the window lands, and the table
/// and release slots' bars beside it.
pub fn high_mmio_gap_mb(window: &DataWindow) -> u64 {
    let bars = 2 * window.window_bytes + GRANTS_TABLE_BYTES.next_power_of_two() * 2;
    bars.div_ceil(1024 * 1024)
}

/// Writes the grants table's header into `table` (the start of the section, zero after the
/// header) for a data window of `data_len` whose release slots take its first `ack_bytes`,
/// with the id `id`. False when `table` is too short.
pub fn write_grants_header(table: &mut [u8], id: u64, data_len: u64, ack_bytes: u64) -> bool {
    if (table.len() as u64) < GRANTS_HEADER_BYTES {
        return false;
    }
    table[..8].copy_from_slice(&GRANTS_MAGIC);
    let fields = [id, data_len, GRANULE, ack_bytes, 0, 1, GRANT_SLOTS];
    for (i, value) in fields.iter().enumerate() {
        let at = 8 + i * 8;
        table[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }
    true
}

/// The value `vendor.dsa.graphics_memory` and the kernel's parameter take once both regions of
/// a host that names fixed regions are known: `0x<grants address>,<grants length>,0x<data
/// address>,<data length>`, the addresses as the host reported them. The release slots are
/// then the data region's first [`RELEASE_SLOT_BYTES`].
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
                GRANTS_TABLE_BYTES.next_power_of_two(),
                RELEASE_SLOT_BYTES.next_power_of_two(),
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
}

impl<M: PieceMapper> GraphicsPieces<M> {
    pub fn new(window: DataWindow, mapper: M) -> GraphicsPieces<M> {
        GraphicsPieces {
            window,
            mapper,
            pieces: BTreeMap::new(),
            backed: 0,
        }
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

    /// Drops every piece: the VM has stopped.
    pub fn clear(&mut self) {
        let offsets: Vec<u64> = self.pieces.keys().copied().collect();
        for offset in offsets {
            self.shrink(offset);
        }
    }
}

/// The service's side of a VM's graphics memory, as the local API reaches it: the renderer asks
/// for a piece, lets one go, or asks which there are when it starts again.
pub trait GraphicsMemoryHost: Send + Sync {
    fn grow(&self, offset: u64, length: u64) -> Result<Piece, PieceRefusal>;
    fn shrink(&self, offset: u64) -> bool;
    fn pieces(&self) -> Vec<Piece>;
    fn window(&self) -> DataWindow;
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
}
