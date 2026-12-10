//! What `/data`'s ext4 keeps for itself, group by group, and the inode tables the host's disk
//! file need not hold.
//!
//! `/data` is as large as the host volume (933 GiB on the owner's PC). Its inode tables take a
//! fixed share of that size: one inode for every 16 KiB of the file system (mke2fs's default
//! inode ratio) at 512 bytes each (Android's `-I 512`), so about 3.1% of the volume, 29 GiB of
//! 933 GiB, whether Android uses a hundred files or a million. ext4 leaves most of them uninitialized: a group's descriptor
//! says how many of its inodes were never used (`bg_itable_unused`), and the kernel and e2fsck
//! never read past that point. The blocks past it are written only to fill them with zeros:
//! by the kernel's lazy init thread after mount, or by an online resize for the groups it adds,
//! and then the group is marked `INODE_ZEROED`. Those zeros are what the host's disk file held.
//!
//! The guest no longer writes them: `/data` is mounted with `noinit_itable`, so the lazy init
//! thread zeroes nothing, and DSA's kernel leaves the tables of groups an online resize adds
//! uninitialized under that option. A disk whose tables were zeroed before has them given back
//! once, before `/data` is mounted ([`release_zeroed_tables`]): the blocks past each group's
//! used inodes are discarded, which the host's sparse disk file turns into holes, and the group
//! loses its `INODE_ZEROED` mark, which the mount option keeps from being zeroed again. A
//! discarded block reads back as zeros or as what it held before, which was zeros, and nothing
//! reads it anyway, so a failure at any point leaves the file system as it was.
//!
//! The same descriptors say which of the blocks ext4 counts as in use it never wrote
//! ([`unwritten_bytes`]): the inode table past each group's used inodes when the group is not
//! marked zeroed, and the bitmaps of groups whose bitmap is still uninitialized. The daemon
//! takes them out of the use it reports to the host, which compares it with what the disk file
//! holds.
//!
//! The layout comes from the superblock and the group descriptor blocks, as ext4 lays them out
//! on disk (little-endian). One without group descriptor checksums has no uninitialized groups
//! at all.
//!
//! The descriptor blocks are where the kernel looks for them (`descriptor_loc`): one after
//! another after the superblock, or with `meta_bg`, from block `s_first_meta_bg` on, each at the
//! start of the first group it describes. A disk made by an older DSA can have `meta_bg`: its
//! `/data` was made at 64 GiB, and when the guest grows it online to the host volume past the
//! descriptor blocks it has and those reserved for growth (`resize_inode`), the kernel turns it
//! into `meta_bg` to place the descriptors of the groups it adds. Its zeroed tables are the
//! largest of all, since every group the growth added had its table zeroed.

use std::io;

/// The superblock's offset on the device.
pub const SUPERBLOCK_OFFSET: u64 = 1024;
/// The superblock's size.
pub const SUPERBLOCK_BYTES: usize = 1024;

const MAGIC: u16 = 0xEF53;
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
const INCOMPAT_CSUM_SEED: u32 = 0x2000;
/// `COMPAT_SPARSE_SUPER2`: superblock backups only in the two groups `s_backup_bgs` names.
const COMPAT_SPARSE_SUPER2: u32 = 0x0200;
/// `RO_COMPAT_SPARSE_SUPER`: superblock backups only in groups 0, 1 and powers of 3, 5 and 7.
const RO_COMPAT_SPARSE_SUPER: u32 = 0x0001;
const RO_COMPAT_GDT_CSUM: u32 = 0x0010;
const RO_COMPAT_METADATA_CSUM: u32 = 0x0400;

/// `bg_flags`: the group's inode bitmap and table are not initialized.
pub const BG_INODE_UNINIT: u16 = 0x0001;
/// `bg_flags`: the group's block bitmap is not initialized.
pub const BG_BLOCK_UNINIT: u16 = 0x0002;
/// `bg_flags`: the group's inode table is zeroed.
pub const BG_INODE_ZEROED: u16 = 0x0004;

/// Where the descriptor's checksum is.
pub const DESC_CHECKSUM: usize = 0x1E;
/// Where the superblock's UUID is.
const SB_UUID: usize = 0x68;
/// Where the superblock's own checksum is (`metadata_csum`).
const SB_CHECKSUM: usize = 0x3FC;

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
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
        let itable_unused = u64::from(u16_at(d, 0x1C))
            | if wide {
                u64::from(u16_at(d, 0x32)) << 16
            } else {
                0
            };
        let inode_table = u64::from(u32_at(d, 0x08))
            | if wide {
                u64::from(u32_at(d, 0x28)) << 32
            } else {
                0
            };
        Group {
            flags: u16_at(d, 0x12),
            itable_unused,
            inode_table,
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
}

/// Gives the superblock `sb` the UUID `uuid`, and with `metadata_csum` its checksum for it.
/// A file system whose metadata checksums are seeded from the UUID (`metadata_csum` without
/// `metadata_csum_seed`) is refused: every checksum in it would change.
pub fn set_superblock_uuid(sb: &mut [u8], uuid: [u8; 16]) -> Result<(), String> {
    if sb.len() < SUPERBLOCK_BYTES || u16_at(sb, 0x38) != MAGIC {
        return Err("there is no ext4 superblock here".into());
    }
    let csum = u32_at(sb, 0x64) & RO_COMPAT_METADATA_CSUM != 0;
    if csum && u32_at(sb, 0x60) & INCOMPAT_CSUM_SEED == 0 {
        return Err("its metadata checksums are seeded from its UUID".into());
    }
    sb[SB_UUID..SB_UUID + 16].copy_from_slice(&uuid);
    if csum {
        let sum = crc32c(!0, &sb[..SB_CHECKSUM]);
        sb[SB_CHECKSUM..SB_CHECKSUM + 4].copy_from_slice(&sum.to_le_bytes());
    }
    Ok(())
}

/// The descriptors `table` of the file system whose superblock is `sb`, with the checksums
/// they carry once its UUID is `uuid` (`uninit_bg` checksums the UUID into each), and `sb`
/// given that UUID ([`set_superblock_uuid`]). The descriptors must carry the checksums this
/// reckons for the old UUID first, the proof that this reads them as the kernel does.
pub fn with_new_uuid(sb: &mut [u8], table: &[u8], uuid: [u8; 16]) -> Result<Vec<u8>, String> {
    let old = Layout::parse(sb)?;
    if table.len() < old.table_bytes() {
        return Err("the group descriptor table is short".into());
    }
    old.checksums_hold(table)?;
    set_superblock_uuid(sb, uuid)?;
    let new = Layout::parse(sb)?;
    let mut out = table[..new.table_bytes()].to_vec();
    if new.checksum != Checksum::None {
        for g in 0..new.groups {
            let at = g as usize * new.desc_bytes;
            let sum = new.desc_checksum(&out[at..at + new.desc_bytes], g);
            out[at + DESC_CHECKSUM..at + DESC_CHECKSUM + 2].copy_from_slice(&sum.to_le_bytes());
        }
    }
    Ok(out)
}

/// The bytes among the blocks ext4 counts as in use that it never wrote, by the descriptors in
/// `table`: past each group's used inodes, the inode table of a group not marked zeroed, and
/// the inode and block bitmaps of a group whose bitmap is still uninitialized (mke2fs and an
/// online resize write neither for such a group).
pub fn unwritten_bytes(layout: &Layout, table: &[u8]) -> u64 {
    if layout.checksum == Checksum::None {
        // Every group is initialized and every table written.
        return 0;
    }
    let mut blocks = 0u64;
    for g in 0..layout.groups {
        let group = layout.group(table, g);
        if group.flags & BG_INODE_ZEROED == 0 {
            blocks += layout.itable_blocks() - layout.used_itable_blocks(&group);
        }
        if group.flags & BG_INODE_UNINIT != 0 {
            blocks += 1;
        }
        if group.flags & BG_BLOCK_UNINIT != 0 {
            blocks += 1;
        }
    }
    blocks * layout.block_bytes
}

/// What [`plan_release`] would do: the byte ranges of zeroed inode tables to discard, and the
/// descriptor table with those groups' `INODE_ZEROED` mark taken off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// `(offset, length)` in bytes on the device, adjacent ranges joined.
    pub ranges: Vec<(u64, u64)>,
    pub table: Vec<u8>,
    /// The groups released.
    pub groups: u32,
    /// The bytes the ranges hold in all.
    pub bytes: u64,
}

/// Plans giving back the zeroed, unused part of every inode table in `table`. `None` when no
/// group has one. A file system this cannot safely change is an error, and nothing is planned:
/// one not unmounted cleanly, and one whose descriptors' checksums are not what this reckons.
pub fn plan_release(layout: &Layout, table: &[u8]) -> Result<Option<Release>, String> {
    if layout.checksum == Checksum::None {
        // Without group checksums every table is initialized, and used past any count.
        return Ok(None);
    }
    if !layout.clean {
        return Err(
            "the file system was not unmounted cleanly; it is left for the mount to recover".into(),
        );
    }
    if table.len() < layout.table_bytes() {
        return Err("the group descriptor table is short".into());
    }
    layout.checksums_hold(table)?;
    let mut out = table[..layout.table_bytes()].to_vec();
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    let (mut groups, mut bytes) = (0u32, 0u64);
    for g in 0..layout.groups {
        let group = layout.group(&out, g);
        if group.flags & BG_INODE_ZEROED == 0 {
            continue;
        }
        let used = layout.used_itable_blocks(&group);
        let free = layout.itable_blocks() - used;
        if free > 0 {
            let start = (group.inode_table + used) * layout.block_bytes;
            let len = free * layout.block_bytes;
            match ranges.last_mut() {
                Some((at, l)) if *at + *l == start => *l += len,
                _ => ranges.push((start, len)),
            }
            bytes += len;
        }
        // Even a group with no unused table loses the mark, so every group is in one state:
        // the kernel never zeroes, and the table past the used inodes is never written.
        let at = g as usize * layout.desc_bytes;
        let flags = group.flags & !BG_INODE_ZEROED;
        out[at + 0x12..at + 0x14].copy_from_slice(&flags.to_le_bytes());
        let sum = layout.desc_checksum(&out[at..at + layout.desc_bytes], g);
        out[at + DESC_CHECKSUM..at + DESC_CHECKSUM + 2].copy_from_slice(&sum.to_le_bytes());
        groups += 1;
    }
    if groups == 0 {
        return Ok(None);
    }
    Ok(Some(Release {
        ranges,
        table: out,
        groups,
        bytes,
    }))
}

/// The block device the file system is on, as [`release_zeroed_tables`] and
/// [`device_unwritten_bytes`] use it.
pub trait BlockDevice {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()>;
    /// Discards `len` bytes at `offset` (BLKDISCARD).
    fn discard(&mut self, offset: u64, len: u64) -> io::Result<()>;
    /// Puts what was written on the disk.
    fn flush(&mut self) -> io::Result<()>;
    /// The device's size in bytes (BLKGETSIZE64).
    fn size(&mut self) -> io::Result<u64> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

impl<T: BlockDevice + ?Sized> BlockDevice for &mut T {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        (**self).read_at(offset, buf)
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
        (**self).write_at(offset, buf)
    }
    fn discard(&mut self, offset: u64, len: u64) -> io::Result<()> {
        (**self).discard(offset, len)
    }
    fn flush(&mut self) -> io::Result<()> {
        (**self).flush()
    }
    fn size(&mut self) -> io::Result<u64> {
        (**self).size()
    }
}

/// Reads the layout and every group's descriptor from `device`: the descriptors of all groups
/// one after another, wherever their blocks are ([`Layout::desc_block_offset`]).
pub fn read_layout(device: &mut dyn BlockDevice) -> Result<(Layout, Vec<u8>), String> {
    let mut sb = vec![0u8; SUPERBLOCK_BYTES];
    device
        .read_at(SUPERBLOCK_OFFSET, &mut sb)
        .map_err(|e| format!("the superblock could not be read: {e}"))?;
    let layout = Layout::parse(&sb)?;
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
        device
            .read_at(at, &mut table[start..start + run as usize * block])
            .map_err(|e| {
                format!(
                    "group descriptor block {n} could not be read at {} MiB: {e}",
                    at >> 20
                )
            })?;
        n += run;
    }
    table.truncate(layout.table_bytes());
    Ok((layout, table))
}

/// The bytes the file system on `device` counts as in use but never wrote
/// ([`unwritten_bytes`]). `device` may be mounted: its descriptors are read through the
/// device's page cache, which holds the mounted file system's own copy of them.
pub fn device_unwritten_bytes(device: &mut dyn BlockDevice) -> Result<u64, String> {
    let (layout, table) = read_layout(device)?;
    Ok(unwritten_bytes(&layout, &table))
}

/// What [`release_zeroed_tables`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Released {
    /// No group had a zeroed table to give back.
    Nothing,
    /// The groups' zeroed tables were discarded and their mark taken off.
    Released { groups: u32, bytes: u64 },
}

/// Gives back the zeroed, unused part of every inode table of the unmounted file system on
/// `device`: discards those blocks, then takes the groups' `INODE_ZEROED` mark off and writes
/// the descriptor blocks that changed. A discard that fails leaves the descriptors as they
/// were; the blocks it reached read as zeros, as before, and nothing reads them.
pub fn release_zeroed_tables(device: &mut dyn BlockDevice) -> Result<Released, String> {
    let (layout, table) = read_layout(device)?;
    let Some(release) = plan_release(&layout, &table)? else {
        return Ok(Released::Nothing);
    };
    for &(offset, len) in &release.ranges {
        device.discard(offset, len).map_err(|e| {
            format!(
                "{} MiB at {} MiB could not be discarded, so no group was changed: {e}",
                len >> 20,
                offset >> 20
            )
        })?;
    }
    let block = layout.block_bytes as usize;
    for (n, (old, new)) in table
        .chunks(block)
        .zip(release.table.chunks(block))
        .enumerate()
    {
        if old != new {
            // The primary copy, which the kernel and e2fsck read; a backup is read only when
            // the primary is damaged, and its INODE_ZEROED mark then only zeroes a table again.
            device
                .write_at(layout.desc_block_offset(n as u64), new)
                .map_err(|e| format!("a group descriptor block could not be written: {e}"))?;
        }
    }
    device
        .flush()
        .map_err(|e| format!("the group descriptors could not be put on the disk: {e}"))?;
    Ok(Released::Released {
        groups: release.groups,
        bytes: release.bytes,
    })
}

/// The command line mode init runs before `/data` is mounted.
pub const MODE: &str = "--data-itable";

/// Gives back the zeroed inode tables of `device` ([`release_zeroed_tables`]) and says what
/// happened in one line to `say`, which goes to Android's kernel log. Returns the exit status:
/// 0 whatever happened, since `/data` mounts as it is either way.
pub fn run(device: io::Result<&mut dyn BlockDevice>, say: &dyn Fn(&str)) -> i32 {
    let device = match device {
        Ok(device) => device,
        Err(e) => {
            say(&format!(
                "disk: /data's partition could not be opened to give back its zeroed inode \
                 tables, so they stay as they are: {e}"
            ));
            return 0;
        }
    };
    match release_zeroed_tables(device) {
        Ok(Released::Nothing) => {}
        Ok(Released::Released { groups, bytes }) => say(&format!(
            "disk: gave back {} MiB of zeroed inode tables in {groups} groups of /data, which \
             the host's disk file no longer holds",
            bytes >> 20
        )),
        Err(why) => say(&format!(
            "disk: /data's zeroed inode tables stay as they are, and /data is unchanged: {why}"
        )),
    }
    0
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

/// `/data`'s block device on Android.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod system {
    use std::fs::File;
    use std::io;
    use std::os::unix::fs::FileExt;
    use std::os::unix::io::AsRawFd;

    use super::BlockDevice;

    /// `/data`'s partition.
    pub const USERDATA: &str = "/dev/block/by-name/userdata";

    /// `BLKDISCARD`, `_IO(0x12, 119)`: discards a byte range of a block device.
    pub const BLKDISCARD: u32 = 0x1277;

    /// `BLKGETSIZE64`, `_IOR(0x12, 114, size_t)`: a block device's size in bytes.
    pub const BLKGETSIZE64: u32 = 0x8008_1272;

    /// The environment variable init names the descriptor it opened for a service's
    /// `file /dev/block/by-name/userdata r` in: `ANDROID_FILE_` and the path with every
    /// character that is not a letter or a digit made `_`.
    pub fn control_file_variable(path: &str) -> String {
        let name: String = path
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        format!("ANDROID_FILE_{name}")
    }

    /// A block device open as a file.
    pub struct Device(pub File);

    impl Device {
        /// The descriptor init opened for this service on `path` (read only), which lets a
        /// daemon that may not open the device itself read it.
        pub fn from_init(path: &str) -> io::Result<Device> {
            use std::os::unix::io::FromRawFd;
            let variable = control_file_variable(path);
            let fd: i32 = std::env::var(&variable)
                .map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("init gave no descriptor for {path} ({variable})"),
                    )
                })?
                .trim()
                .parse()
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
            // SAFETY: init opened this descriptor for this process alone and nothing else
            // here owns it; the variable is read once.
            Ok(Device(unsafe { File::from_raw_fd(fd) }))
        }

        /// `path` opened to change it, only while no file system is mounted from it
        /// (O_EXCL on a block device fails with EBUSY while one is).
        pub fn open_unmounted(path: &str) -> io::Result<Device> {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_EXCL | libc::O_CLOEXEC)
                .open(path)
                .map(Device)
        }
    }

    impl BlockDevice for Device {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            self.0.read_exact_at(buf, offset)
        }

        fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
            self.0.write_all_at(buf, offset)
        }

        fn discard(&mut self, offset: u64, len: u64) -> io::Result<()> {
            let range: [u64; 2] = [offset, len];
            // SAFETY: an open block device and a pointer to two u64, start and length.
            let done = unsafe { libc::ioctl(self.0.as_raw_fd(), BLKDISCARD as _, range.as_ptr()) };
            if done != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.0.sync_all()
        }

        fn size(&mut self) -> io::Result<u64> {
            let mut bytes: u64 = 0;
            // SAFETY: an open block device and a pointer to the u64 the kernel fills.
            let done = unsafe {
                libc::ioctl(
                    self.0.as_raw_fd(),
                    BLKGETSIZE64 as _,
                    &mut bytes as *mut u64,
                )
            };
            if done != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(bytes)
        }
    }
}
