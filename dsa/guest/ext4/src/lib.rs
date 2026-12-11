//! The layout of the guest's ext4 on disk: what the superblock and the group descriptors say.
//!
//! The guest's daemon reads it to count and give back what ext4 never wrote, and the host to
//! find the same blocks in the user's disk file after Android stops, so it is here once.
//!
//! The descriptor blocks are where the kernel looks for them (`descriptor_loc`): one after
//! another after the superblock, or with `meta_bg`, from block `s_first_meta_bg` on, each at the
//! start of the first group it describes.

use std::io;

mod free;

pub use free::free_space;

/// The superblock's offset on the device.
pub const SUPERBLOCK_OFFSET: u64 = 1024;
/// The superblock's size.
pub const SUPERBLOCK_BYTES: usize = 1024;

/// The superblock's magic number.
pub const MAGIC: u16 = 0xEF53;
/// The most bytes of group descriptors [`Layout::check_within`] lets be read: more than a
/// 16 TiB file system of 128 MiB groups has.
const LARGEST_TABLE: usize = 64 << 20;
/// `s_state`: cleanly unmounted.
const STATE_VALID: u16 = 0x0001;
/// `s_state`: errors were found.
const STATE_ERROR: u16 = 0x0002;
/// `INCOMPAT_RECOVER`: the journal has to be replayed before the file system is consistent.
const INCOMPAT_RECOVER: u32 = 0x0004;
/// `INCOMPAT_JOURNAL_DEV`: an external journal device, not a file system.
const INCOMPAT_JOURNAL_DEV: u32 = 0x0008;
const INCOMPAT_META_BG: u32 = 0x0010;
const INCOMPAT_64BIT: u32 = 0x0080;
/// `INCOMPAT_CSUM_SEED`: the checksums' seed is kept in the superblock.
pub const INCOMPAT_CSUM_SEED: u32 = 0x2000;
/// `COMPAT_SPARSE_SUPER2`: superblock backups only in the two groups `s_backup_bgs` names.
const COMPAT_SPARSE_SUPER2: u32 = 0x0200;
/// `RO_COMPAT_SPARSE_SUPER`: superblock backups only in groups 0, 1 and powers of 3, 5 and 7.
const RO_COMPAT_SPARSE_SUPER: u32 = 0x0001;
const RO_COMPAT_GDT_CSUM: u32 = 0x0010;
/// `RO_COMPAT_BIGALLOC`: the block bitmaps count clusters of blocks.
const RO_COMPAT_BIGALLOC: u32 = 0x0200;
/// `RO_COMPAT_METADATA_CSUM`: the metadata is checksummed with CRC-32C.
pub const RO_COMPAT_METADATA_CSUM: u32 = 0x0400;

/// `bg_flags`: the group's inode bitmap and table are not initialized.
pub const BG_INODE_UNINIT: u16 = 0x0001;
/// `bg_flags`: the group's block bitmap is not initialized.
pub const BG_BLOCK_UNINIT: u16 = 0x0002;
/// `bg_flags`: the group's inode table is zeroed.
pub const BG_INODE_ZEROED: u16 = 0x0004;

/// Where the descriptor's checksum is.
pub const DESC_CHECKSUM: usize = 0x1E;
/// Where the superblock's UUID is.
pub const SB_UUID: usize = 0x68;
/// Where the superblock's own checksum is (`metadata_csum`).
pub const SB_CHECKSUM: usize = 0x3FC;

/// The little-endian number at `at`.
pub fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

/// The little-endian number at `at`.
pub fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// How the group descriptors are checksummed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checksum {
    /// No checksum: the file system has no uninitialized groups.
    None,
    /// `uninit_bg`: CRC-16 over the file system's UUID, the group number and the descriptor.
    Crc16,
    /// `metadata_csum`: the low 16 bits of a CRC-32C, seeded with this.
    Crc32c(u32),
}

/// What the superblock says of the file system's layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub block_bytes: u64,
    pub blocks_count: u64,
    pub first_data_block: u64,
    pub blocks_per_group: u64,
    pub inodes_per_group: u64,
    pub inode_bytes: u64,
    pub desc_bytes: usize,
    pub groups: u32,
    pub checksum: Checksum,
    uuid: [u8; 16],
    /// Unmounted cleanly, with no errors and no journal to replay.
    pub clean: bool,
    pub meta_bg: bool,
    /// With `meta_bg`, the first descriptor block placed in the group it describes; the ones
    /// before it follow the superblock.
    pub first_meta_bg: u64,
    /// Which groups hold a superblock backup.
    backups: Backups,
}

/// Which groups hold a copy of the superblock, which comes before a `meta_bg` descriptor block
/// in the same group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backups {
    /// Every group.
    All,
    /// Groups 0 and 1 and the powers of 3, 5 and 7 (`sparse_super`).
    Sparse,
    /// Group 0 and the two groups named (`sparse_super2`).
    Two([u64; 2]),
}

/// One group's descriptor, the parts this reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Group {
    pub flags: u16,
    pub itable_unused: u64,
    /// The first block of the group's inode table.
    pub inode_table: u64,
    /// The block its block bitmap is in.
    pub block_bitmap: u64,
    /// The block its inode bitmap is in.
    pub inode_bitmap: u64,
    pub free_blocks: u64,
    pub free_inodes: u64,
    /// The bitmaps' checksums (`metadata_csum`), of which a descriptor of 32 bytes holds the
    /// low halves.
    pub block_bitmap_checksum: u32,
    pub inode_bitmap_checksum: u32,
}

impl Layout {
    /// Reads the superblock `sb` (the [`SUPERBLOCK_BYTES`] at [`SUPERBLOCK_OFFSET`]).
    pub fn parse(sb: &[u8]) -> Result<Layout, String> {
        if sb.len() < SUPERBLOCK_BYTES {
            return Err("the superblock is short".into());
        }
        if u16_at(sb, 0x38) != MAGIC {
            return Err("there is no ext4 file system here".into());
        }
        let log_block = u32_at(sb, 0x18);
        if log_block > 6 {
            return Err(format!("the block size 1 KiB << {log_block} is not ext4's"));
        }
        let block_bytes = 1024u64 << log_block;
        let incompat = u32_at(sb, 0x60);
        let ro_compat = u32_at(sb, 0x64);
        if incompat & INCOMPAT_JOURNAL_DEV != 0 {
            return Err("this is a journal device, not a file system".into());
        }
        let wide = incompat & INCOMPAT_64BIT != 0;
        let blocks_count = u64::from(u32_at(sb, 0x04))
            | if wide {
                u64::from(u32_at(sb, 0x150)) << 32
            } else {
                0
            };
        let first_data_block = u64::from(u32_at(sb, 0x14));
        let blocks_per_group = u64::from(u32_at(sb, 0x20));
        let inodes_per_group = u64::from(u32_at(sb, 0x28));
        let inode_bytes = if u32_at(sb, 0x4C) == 0 {
            128
        } else {
            u64::from(u16_at(sb, 0x58))
        };
        let desc_bytes = if wide {
            usize::from(u16_at(sb, 0xFE))
        } else {
            32
        };
        if blocks_per_group == 0
            || inodes_per_group == 0
            || inode_bytes == 0
            || !(32..=1024).contains(&desc_bytes)
            || blocks_count <= first_data_block
        {
            return Err("the superblock's group geometry is not valid".into());
        }
        let groups = (blocks_count - first_data_block).div_ceil(blocks_per_group);
        let groups = u32::try_from(groups).map_err(|_| "too many groups".to_string())?;
        let mut uuid = [0u8; 16];
        uuid.copy_from_slice(&sb[0x68..0x78]);
        let checksum = if ro_compat & RO_COMPAT_METADATA_CSUM != 0 {
            let seed = if incompat & INCOMPAT_CSUM_SEED != 0 {
                u32_at(sb, 0x270)
            } else {
                crc32c(!0, &uuid)
            };
            Checksum::Crc32c(seed)
        } else if ro_compat & RO_COMPAT_GDT_CSUM != 0 {
            Checksum::Crc16
        } else {
            Checksum::None
        };
        let state = u16_at(sb, 0x3A);
        let compat = u32_at(sb, 0x5C);
        let backups = if compat & COMPAT_SPARSE_SUPER2 != 0 {
            Backups::Two([u64::from(u32_at(sb, 0x24C)), u64::from(u32_at(sb, 0x250))])
        } else if ro_compat & RO_COMPAT_SPARSE_SUPER != 0 {
            Backups::Sparse
        } else {
            Backups::All
        };
        if block_bytes < desc_bytes as u64 {
            return Err("a group descriptor is larger than a block".into());
        }
        Ok(Layout {
            block_bytes,
            blocks_count,
            first_data_block,
            blocks_per_group,
            inodes_per_group,
            inode_bytes,
            desc_bytes,
            groups,
            checksum,
            uuid,
            clean: state & STATE_VALID != 0
                && state & STATE_ERROR == 0
                && incompat & INCOMPAT_RECOVER == 0,
            meta_bg: incompat & INCOMPAT_META_BG != 0,
            first_meta_bg: u64::from(u32_at(sb, 0x104)),
            backups,
        })
    }

    /// Where the group descriptors start on the device: the block after the superblock's. Without
    /// `meta_bg` the whole table follows from here; with it, see [`Layout::desc_block_offset`].
    pub fn table_offset(&self) -> u64 {
        (self.first_data_block + 1) * self.block_bytes
    }

    /// The descriptors' size in bytes, all groups together, as [`read_layout`] returns them.
    pub fn table_bytes(&self) -> usize {
        self.groups as usize * self.desc_bytes
    }

    /// How many descriptors one block holds.
    pub fn descs_per_block(&self) -> u64 {
        self.block_bytes / self.desc_bytes as u64
    }

    /// How many blocks the descriptors take.
    pub fn desc_blocks(&self) -> u64 {
        u64::from(self.groups).div_ceil(self.descs_per_block())
    }

    /// Whether group `group` holds a copy of the superblock (the kernel's `ext4_bg_has_super`).
    pub fn has_super(&self, group: u64) -> bool {
        fn power_of(mut a: u64, b: u64) -> bool {
            loop {
                if a < b {
                    return false;
                }
                if a == b {
                    return true;
                }
                if a % b != 0 {
                    return false;
                }
                a /= b;
            }
        }
        if group == 0 {
            return true;
        }
        match self.backups {
            Backups::Two(groups) => groups.contains(&group),
            Backups::All => true,
            Backups::Sparse => {
                group == 1
                    || (group & 1 == 1
                        && (power_of(group, 3) || power_of(group, 5) || power_of(group, 7)))
            }
        }
    }

    /// Where the primary copy of descriptor block `n` is on the device, as the kernel's
    /// `descriptor_loc` places it: right after the superblock's block, or with `meta_bg` from
    /// `s_first_meta_bg` on, in the first block of group `n` times [`Layout::descs_per_block`],
    /// after that group's superblock backup when it has one.
    pub fn desc_block_offset(&self, n: u64) -> u64 {
        let block = if !self.meta_bg || n < self.first_meta_bg {
            self.first_data_block + 1 + n
        } else {
            let group = n * self.descs_per_block();
            let mut skip = u64::from(self.has_super(group));
            // With 1 KiB blocks and no block before the first group, group 0's descriptors
            // still come after the boot block and the superblock.
            if self.block_bytes == 1024 && n == 0 && self.first_data_block == 0 {
                skip += 1;
            }
            self.first_data_block + group * self.blocks_per_group + skip
        };
        block * self.block_bytes
    }

    /// The blocks of one group's inode table.
    pub fn itable_blocks(&self) -> u64 {
        (self.inodes_per_group * self.inode_bytes).div_ceil(self.block_bytes)
    }

    fn desc<'a>(&self, table: &'a [u8], group: u32) -> &'a [u8] {
        let at = group as usize * self.desc_bytes;
        &table[at..at + self.desc_bytes]
    }

    /// Group `group`'s descriptor in `table`.
    pub fn group(&self, table: &[u8], group: u32) -> Group {
        let d = self.desc(table, group);
        let wide = self.desc_bytes >= 64;
        let word = |low: usize, high: usize| {
            let high = if wide { u16_at(d, high) } else { 0 };
            u32::from(u16_at(d, low)) | u32::from(high) << 16
        };
        let block = |low: usize, high: usize| {
            let high = if wide { u32_at(d, high) } else { 0 };
            u64::from(u32_at(d, low)) | u64::from(high) << 32
        };
        Group {
            flags: u16_at(d, 0x12),
            itable_unused: u64::from(word(0x1C, 0x32)),
            inode_table: block(0x08, 0x28),
            block_bitmap: block(0x00, 0x20),
            inode_bitmap: block(0x04, 0x24),
            free_blocks: u64::from(word(0x0C, 0x2C)),
            free_inodes: u64::from(word(0x0E, 0x2E)),
            block_bitmap_checksum: word(0x18, 0x38),
            inode_bitmap_checksum: word(0x1A, 0x3A),
        }
    }

    /// The blocks at the start of a group's inode table that hold its used inodes, which may
    /// have been written; the rest of the table holds none.
    pub fn used_itable_blocks(&self, group: &Group) -> u64 {
        if group.flags & BG_INODE_UNINIT != 0 {
            return 0;
        }
        let used = self.inodes_per_group.saturating_sub(group.itable_unused);
        (used * self.inode_bytes)
            .div_ceil(self.block_bytes)
            .min(self.itable_blocks())
    }

    /// The checksum descriptor `desc` of group `group` should carry.
    pub fn desc_checksum(&self, desc: &[u8], group: u32) -> u16 {
        let number = group.to_le_bytes();
        match self.checksum {
            Checksum::None => 0,
            Checksum::Crc32c(seed) => {
                let mut c = crc32c(seed, &number);
                c = crc32c(c, &desc[..DESC_CHECKSUM]);
                c = crc32c(c, &[0, 0]);
                if desc.len() > DESC_CHECKSUM + 2 {
                    c = crc32c(c, &desc[DESC_CHECKSUM + 2..]);
                }
                (c & 0xFFFF) as u16
            }
            Checksum::Crc16 => {
                let mut c = crc16(0xFFFF, &self.uuid);
                c = crc16(c, &number);
                c = crc16(c, &desc[..DESC_CHECKSUM]);
                if self.desc_bytes >= 64 && desc.len() > DESC_CHECKSUM + 2 {
                    c = crc16(c, &desc[DESC_CHECKSUM + 2..]);
                }
                c
            }
        }
    }

    /// Whether every descriptor in `table` carries the checksum this reckons: the proof that
    /// this reads the descriptors as the kernel does, before any is changed.
    pub fn checksums_hold(&self, table: &[u8]) -> Result<(), String> {
        if self.checksum == Checksum::None {
            return Ok(());
        }
        for g in 0..self.groups {
            let d = self.desc(table, g);
            let stored = u16_at(d, DESC_CHECKSUM);
            let reckoned = self.desc_checksum(d, g);
            if stored != reckoned {
                return Err(format!(
                    "group {g}'s descriptor carries checksum {stored:#06x}, not {reckoned:#06x}"
                ));
            }
        }
        Ok(())
    }

    /// Whether this layout, of the superblock `sb`, fits a device of `device_bytes`: every
    /// number in it is within what ext4 allows and what the device holds, so the descriptors
    /// may be read and the tables looked for where it says. A reader that does not trust the
    /// file system asks before anything else.
    pub fn check_within(&self, sb: &[u8], device_bytes: u64) -> Result<(), String> {
        if u32_at(sb, 0x64) & RO_COMPAT_BIGALLOC != 0 {
            return Err("the file system allocates clusters of blocks (bigalloc)".into());
        }
        if matches!(self.checksum, Checksum::Crc32c(_))
            && crc32c(!0, &sb[..SB_CHECKSUM]) != u32_at(sb, SB_CHECKSUM)
        {
            return Err("the superblock's checksum does not hold".into());
        }
        if self
            .blocks_count
            .checked_mul(self.block_bytes)
            .is_none_or(|bytes| bytes > device_bytes)
        {
            return Err(format!(
                "the file system's {} blocks of {} bytes do not fit the {device_bytes} bytes \
                 it is on",
                self.blocks_count, self.block_bytes
            ));
        }
        if self.blocks_per_group > 8 * self.block_bytes
            || self.itable_blocks() > self.blocks_per_group
            || self.table_bytes() > LARGEST_TABLE
        {
            return Err("the file system's group geometry is not ext4's".into());
        }
        Ok(())
    }
}

/// Reads bytes of the device a file system is on, at an offset.
pub type ReadDevice<'a> = dyn FnMut(u64, &mut [u8]) -> io::Result<()> + 'a;

/// Reads the superblock.
pub fn read_superblock(read: &mut ReadDevice) -> Result<Vec<u8>, String> {
    let mut sb = vec![0u8; SUPERBLOCK_BYTES];
    read(SUPERBLOCK_OFFSET, &mut sb)
        .map_err(|e| format!("the superblock could not be read: {e}"))?;
    Ok(sb)
}

/// Reads every group's descriptor: the descriptors of all groups one after another, wherever
/// their blocks are ([`Layout::desc_block_offset`]).
pub fn read_descriptors(layout: &Layout, read: &mut ReadDevice) -> Result<Vec<u8>, String> {
    if layout.table_bytes() > LARGEST_TABLE {
        return Err(format!(
            "the {} bytes of group descriptors are not plausible",
            layout.table_bytes()
        ));
    }
    let block = layout.block_bytes as usize;
    let mut table = vec![0u8; layout.desc_blocks() as usize * block];
    let mut n = 0u64;
    while n < layout.desc_blocks() {
        // Blocks that follow one another on the device are read at once: the whole table
        // without meta_bg, and the blocks before s_first_meta_bg with it.
        let at = layout.desc_block_offset(n);
        let mut run = 1;
        while n + run < layout.desc_blocks()
            && layout.desc_block_offset(n + run) == at + run * layout.block_bytes
        {
            run += 1;
        }
        let start = n as usize * block;
        read(at, &mut table[start..start + run as usize * block]).map_err(|e| {
            format!(
                "group descriptor block {n} could not be read at {} MiB: {e}",
                at >> 20
            )
        })?;
        n += run;
    }
    table.truncate(layout.table_bytes());
    Ok(table)
}

/// Where the inode tables hold no inode, whatever their groups' marks say: in each group, the
/// blocks past its used inodes. `(offset, length)` in bytes on the device, in order, adjacent
/// ones joined, none counted twice. ext4 reads none of them.
///
/// `layout` passed [`Layout::check_within`]. A file system whose descriptors cannot be trusted
/// is an error: one not unmounted cleanly, without descriptor checksums (its counts of unused
/// inodes mean nothing), with one that does not hold, or with a table outside the file system.
pub fn unused_tables(layout: &Layout, table: &[u8]) -> Result<Vec<(u64, u64)>, String> {
    if !layout.clean {
        return Err("the file system was not unmounted cleanly".into());
    }
    if layout.checksum == Checksum::None {
        return Err("the file system's group descriptors carry no checksum".into());
    }
    if table.len() < layout.table_bytes() {
        return Err("the group descriptor table is short".into());
    }
    layout.checksums_hold(table)?;
    let mut ranges = Vec::new();
    for g in 0..layout.groups {
        let group = layout.group(table, g);
        if group.itable_unused > layout.inodes_per_group {
            return Err(format!("group {g} has more unused inodes than inodes"));
        }
        let end = group.inode_table.checked_add(layout.itable_blocks());
        if group.inode_table <= layout.first_data_block
            || end.is_none_or(|end| end > layout.blocks_count)
        {
            return Err(format!(
                "group {g}'s inode table is outside the file system"
            ));
        }
        let used = layout.used_itable_blocks(&group);
        let free = layout.itable_blocks() - used;
        if free > 0 {
            ranges.push((
                (group.inode_table + used) * layout.block_bytes,
                free * layout.block_bytes,
            ));
        }
    }
    ranges.sort_unstable();
    let mut joined: Vec<(u64, u64)> = Vec::new();
    for (at, len) in ranges {
        match joined.last_mut() {
            Some((start, l)) if at <= *start + *l => *l = (at + len - *start).max(*l),
            _ => joined.push((at, len)),
        }
    }
    Ok(joined)
}

/// CRC-32C (Castagnoli, reflected) over `data` from `crc`, without the final inversion, as the
/// kernel's `crc32c()` and ext4's checksums use it.
pub fn crc32c(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
        }
    }
    crc
}

/// CRC-16 (polynomial 0x8005, reflected) over `data` from `crc`, as the kernel's `crc16()`.
pub fn crc16(mut crc: u16, data: &[u8]) -> u16 {
    for &byte in data {
        crc ^= u16::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xA001
            } else {
                crc >> 1
            };
        }
    }
    crc
}
