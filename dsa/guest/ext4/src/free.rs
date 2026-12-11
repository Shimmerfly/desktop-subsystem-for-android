//! What an unmounted ext4 does not use, proved: the blocks its bitmaps mark free and the inode
//! tables past the inodes in use. What is there may be old data, so nothing but the file system
//! can say it is free, and one mistake would lose a file. So the file system has to say it
//! twice, and the two have to agree to the last block:
//!
//! - **Its bitmaps** say which blocks are free.
//! - **Its inodes** say which blocks are in use: every block that a file's extents, an extent
//!   tree or an extended attribute is in, read from every inode in use, with the superblocks,
//!   descriptors, bitmaps and inode tables of every group. Nothing of this comes from a block
//!   bitmap, and e2fsck rebuilds the bitmaps in this way.
//!
//! Any difference, of one block in either direction, is an error for the whole file system, as
//! is a block with two owners, a count that differs from what its bitmap holds, a checksum that
//! does not hold, a feature this does not know, or one not unmounted cleanly. Android's `/data`
//! has no checksum of its own on a bitmap (`uninit_bg`, not `metadata_csum`); the agreement with
//! the inodes stands in for it, and where there is one it is checked too.
//!
//! The inode tables past the inodes in use are told by the groups' descriptors, which are
//! checksummed: how many inodes were never used. The inode bitmap has to agree, with no inode
//! in use past there, and so do its counts. What is in them is not read: neither ext4 nor
//! e2fsck reads it. An inode that were in use there after all, with even one block, would have
//! that block marked in use and owned by nobody, which is an error as any other difference.
//!
//! What is read may be anything at all: it comes from a guest. A block that has an owner is
//! given no other, so nothing is walked twice and no tree without an end, and there are limits
//! ([`MOST_GROUPS`], [`MOST_PIECES`]) on what is kept in memory, checked before it is.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    crc32c, read_descriptors, read_superblock, u16_at, u32_at, Checksum, Group, Layout, ReadDevice,
    BG_BLOCK_UNINIT, BG_INODE_UNINIT, INCOMPAT_64BIT,
};

/// The block size of every file system this reads, as Android makes them.
const BLOCK: u64 = 4096;
const COMPAT_JOURNAL: u32 = 0x0004;
/// The features that change nothing this reads, or that it reads: any other is refused.
/// A journal, extended attributes, indexed directories, stable inode numbers.
const KNOWN_COMPAT: u32 = COMPAT_JOURNAL | 0x0008 | 0x0020 | 0x0800;
/// File types, meta_bg, extents, 64-bit, flex_bg, the checksum seed, large directories,
/// encryption, folded names.
const KNOWN_INCOMPAT: u32 =
    0x0002 | 0x0010 | 0x0040 | INCOMPAT_64BIT | 0x0200 | 0x2000 | 0x4000 | 0x1_0000 | 0x2_0000;
/// Sparse superblocks, large files, huge files, `uninit_bg`, many links, large inodes, quota,
/// `metadata_csum`, project quota, verity.
const KNOWN_RO_COMPAT: u32 =
    0x0001 | 0x0002 | 0x0008 | 0x0010 | 0x0020 | 0x0040 | 0x0100 | 0x0400 | 0x2000 | 0x8000;

const INODE_EXTENTS: u32 = 0x0008_0000;
const INODE_EA: u32 = 0x0020_0000;
const INODE_INLINE: u32 = 0x1000_0000;
const EXTENT_MAGIC: u16 = 0xF30A;
/// The deepest an extent tree is.
const EXTENT_DEPTH: u16 = 5;
/// An extent longer than this is one of this many fewer blocks that were not written yet.
const EXTENT_WRITTEN: u64 = 32768;

/// The journal's inode, and the magic number its blocks start with.
const JOURNAL_INODE: u64 = 8;
const JOURNAL_MAGIC: u32 = 0xC03B_3998;

/// The most groups: 32 TiB in those of 128 MiB Android makes.
const MOST_GROUPS: u32 = 1 << 18;
/// The most pieces blocks in use may be in, some 100 MB to remember: forty times what a disk
/// with 15 GiB of files has.
const MOST_PIECES: usize = 1 << 21;

/// Blocks with an owner, from `start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Owned {
    start: u64,
    len: u64,
    /// A group's own, rather than an inode's.
    group: bool,
}

impl Owned {
    fn end(&self) -> u64 {
        self.start + self.len
    }
}

/// Every block with an owner, none with two.
struct Owners {
    blocks_count: u64,
    /// The most pieces: more are refused.
    most: usize,
    /// By where each starts.
    pieces: BTreeMap<u64, Owned>,
}

impl Owners {
    fn new(blocks_count: u64, most: usize) -> Owners {
        Owners {
            blocks_count,
            most,
            pieces: BTreeMap::new(),
        }
    }

    /// Adds `len` blocks at `start`, which have to be in the file system and nobody's yet.
    fn own(&mut self, start: u64, len: u64, group: bool) -> Result<(), String> {
        let end = start
            .checked_add(len)
            .filter(|end| *end <= self.blocks_count && len > 0 && (start > 0 || group))
            .ok_or_else(|| format!("{len} blocks at {start} are outside the file system"))?;
        // No two overlap, so only the last that starts before the end can reach in.
        if let Some((_, last)) = self.pieces.range(..end).next_back() {
            if last.end() > start {
                return Err(format!("block {} has two owners", start.max(last.start)));
            }
        }
        if self.pieces.len() >= self.most {
            return Err(too_many(self.most));
        }
        self.pieces.insert(start, Owned { start, len, group });
        Ok(())
    }
}

fn too_many(most: usize) -> String {
    format!("what is in use is in more than {most} pieces")
}

/// What the file system on a device of `device_bytes`, read with `read`, does not use:
/// `(offset, length)` in bytes on the device, in order, none touching another. An error says
/// why that cannot be proved, or what could not be read.
pub fn free_space(read: &mut ReadDevice, device_bytes: u64) -> Result<Vec<(u64, u64)>, String> {
    let (layout, sb) = layout(read, device_bytes)?;
    let table = read_descriptors(&layout, read)?;
    layout.checksums_hold(&table)?;
    let groups: Vec<Group> = (0..layout.groups)
        .map(|g| layout.group(&table, g))
        .collect();
    counts(&layout, &sb, &groups)?;
    // The groups' own first: what is read next is where it has to be, and is read once.
    let mut owners = Owners::new(layout.blocks_count, MOST_PIECES);
    group_blocks(&layout, &groups, &mut owners)?;
    journal_is_empty(&layout, &sb, &groups[0], read)?;
    inode_blocks(&layout, &sb, &groups, read, &mut owners)?;
    let owned: Vec<Owned> = owners.pieces.into_values().collect();

    let mut ranges = Vec::new();
    bitmap_blocks(&layout, &groups, &owned, read, &mut ranges)?;
    for group in &groups {
        let used = layout.used_itable_blocks(group);
        ranges.push((group.inode_table + used, layout.itable_blocks() - used));
    }
    let ranges = joined(ranges);
    check_nobodys(&layout, &groups, &owned, &ranges)?;
    Ok(ranges
        .into_iter()
        .map(|(start, len)| (start * BLOCK, len * BLOCK))
        .collect())
}

/// The layout, of a file system of which nothing is unknown.
fn layout(read: &mut ReadDevice, device_bytes: u64) -> Result<(Layout, Vec<u8>), String> {
    // ext4 leaves the first kibibyte alone. Something that keeps its notes in free blocks, as
    // dm-bow does during a checkpoint, starts there.
    let mut start = [0u8; 1024];
    read(0, &mut start).map_err(|e| format!("the device's start could not be read: {e}"))?;
    if start.iter().any(|&b| b != 0) {
        return Err("something other than ext4 is at the device's start".into());
    }
    let sb = read_superblock(read)?;
    let layout = Layout::parse(&sb)?;
    layout.check_within(&sb, device_bytes)?;
    if !layout.clean {
        return Err("the file system was not unmounted cleanly".into());
    }
    if u32_at(&sb, 0xE8) != 0 {
        return Err("the file system has files to remove at its next mount".into());
    }
    if layout.checksum == Checksum::None {
        return Err("the file system's group descriptors carry no checksum".into());
    }
    let unknown = [
        ("compatible", u32_at(&sb, 0x5C) & !KNOWN_COMPAT),
        ("incompatible", u32_at(&sb, 0x60) & !KNOWN_INCOMPAT),
        ("read-only", u32_at(&sb, 0x64) & !KNOWN_RO_COMPAT),
    ];
    for (kind, bits) in unknown {
        if bits != 0 {
            return Err(format!(
                "the file system has unknown {kind} features {bits:#x}"
            ));
        }
    }
    if layout.block_bytes != BLOCK
        || layout.first_data_block != 0
        || layout.blocks_per_group % 8 != 0
        || layout.inodes_per_group % 8 != 0
        || layout.inodes_per_group > 8 * BLOCK
        || layout.groups > MOST_GROUPS
        || !(128..=BLOCK).contains(&layout.inode_bytes)
        || !layout.inode_bytes.is_power_of_two()
        || u16_at(&sb, 0xCE) != 0
        || (layout.meta_bg && layout.first_meta_bg > layout.desc_blocks())
        || u64::from(u32_at(&sb, 0)) != u64::from(layout.groups) * layout.inodes_per_group
    {
        return Err("the file system is not laid out as Android's".into());
    }
    Ok((layout, sb))
}

/// Checks the descriptors' counts add up to the superblock's.
fn counts(layout: &Layout, sb: &[u8], groups: &[Group]) -> Result<(), String> {
    let high = if u32_at(sb, 0x60) & INCOMPAT_64BIT != 0 {
        u64::from(u32_at(sb, 0x158)) << 32
    } else {
        0
    };
    let said = (
        u64::from(u32_at(sb, 0x0C)) | high,
        u64::from(u32_at(sb, 0x10)),
    );
    let sum = groups.iter().fold((0, 0), |sum, group| {
        (sum.0 + group.free_blocks, sum.1 + group.free_inodes)
    });
    if sum != said {
        return Err(format!(
            "the groups have {} free blocks and {} free inodes, and the superblock says {} and {}",
            sum.0, sum.1, said.0, said.1
        ));
    }
    for (g, group) in groups.iter().enumerate() {
        if group.itable_unused > layout.inodes_per_group {
            return Err(format!("group {g} has more unused inodes than inodes"));
        }
        if group.flags & BG_INODE_UNINIT != 0
            && (group.itable_unused, group.free_inodes)
                != (layout.inodes_per_group, layout.inodes_per_group)
        {
            return Err(format!("group {g} has inodes in a table never made"));
        }
    }
    Ok(())
}

/// Checks nothing in the journal waits to be written: its inode is in group 0, described by
/// `group`.
fn journal_is_empty(
    layout: &Layout,
    sb: &[u8],
    group: &Group,
    read: &mut ReadDevice,
) -> Result<(), String> {
    if u32_at(sb, 0x5C) & COMPAT_JOURNAL == 0 {
        return Ok(());
    }
    if u64::from(u32_at(sb, 0xE0)) != JOURNAL_INODE {
        return Err("the journal is not where ext4 makes it".into());
    }
    let failed = |e| format!("the journal could not be read: {e}");
    let mut inode = [0u8; 128];
    read(
        group.inode_table * BLOCK + (JOURNAL_INODE - 1) * layout.inode_bytes,
        &mut inode,
    )
    .map_err(failed)?;
    if u32_at(&inode, 0x20) & INODE_EXTENTS == 0 {
        return Err("the journal is not in extents".into());
    }
    // Down the first entries to the first block.
    let mut node = inode[0x28..0x64].to_vec();
    for _ in 0..=EXTENT_DEPTH {
        if u16_at(&node, 0) != EXTENT_MAGIC || u16_at(&node, 2) == 0 || u32_at(&node, 12) != 0 {
            break;
        }
        let leaf = u16_at(&node, 6) == 0;
        let block = if leaf {
            u64::from(u32_at(&node, 20)) | u64::from(u16_at(&node, 18)) << 32
        } else {
            u64::from(u32_at(&node, 16)) | u64::from(u16_at(&node, 20)) << 32
        };
        if block >= layout.blocks_count {
            break;
        }
        node = vec![0u8; BLOCK as usize];
        read(block * BLOCK, &mut node).map_err(failed)?;
        if leaf {
            let big = |at: usize| u32_at(&node, at).swap_bytes();
            // The superblock, of either version, and where its log starts.
            return match (big(0), big(4), big(0x1C)) {
                (JOURNAL_MAGIC, 3 | 4, 0) => Ok(()),
                (JOURNAL_MAGIC, 3 | 4, _) => Err("the journal is not empty".into()),
                _ => Err("the journal has no superblock".into()),
            };
        }
    }
    Err("the journal's extent tree is not valid".into())
}

/// How many blocks at the start of `group` the superblock and descriptors, or a copy of them,
/// take (the kernel's `ext4_num_base_meta_blocks`).
fn base_blocks(layout: &Layout, group: u64) -> u64 {
    let per_block = layout.descs_per_block();
    let has_super = layout.has_super(group);
    let descs = if !layout.meta_bg || group < layout.first_meta_bg * per_block {
        match (has_super, layout.meta_bg) {
            (false, _) => 0,
            (true, true) => layout.first_meta_bg,
            (true, false) => layout.desc_blocks(),
        }
    } else {
        // The first two groups and the last of those one block describes.
        u64::from([0, 1, per_block - 1].contains(&(group % per_block)))
    };
    u64::from(has_super) + descs
}

/// Adds the blocks the groups themselves take: the superblocks and descriptors with their
/// copies, the bitmaps and the inode tables.
fn group_blocks(layout: &Layout, groups: &[Group], owners: &mut Owners) -> Result<(), String> {
    for (g, group) in groups.iter().enumerate() {
        let base = base_blocks(layout, g as u64);
        if base > 0 {
            owners.own(g as u64 * layout.blocks_per_group, base, true)?;
        }
        owners.own(group.block_bitmap, 1, true)?;
        owners.own(group.inode_bitmap, 1, true)?;
        owners
            .own(group.inode_table, layout.itable_blocks(), true)
            .map_err(|why| format!("group {g}'s inode table: {why}"))?;
    }
    Ok(())
}

fn bit(bitmap: &[u8], at: u64) -> bool {
    bitmap[(at / 8) as usize] >> (at % 8) & 1 != 0
}

/// Whether the checksum `stored` in a descriptor is `bitmap`'s, when the file system has those.
fn bitmap_checksum_holds(layout: &Layout, bitmap: &[u8], stored: u32) -> bool {
    match layout.checksum {
        Checksum::Crc32c(seed) => {
            let sum = crc32c(seed, bitmap);
            if layout.desc_bytes >= 64 {
                sum == stored
            } else {
                sum & 0xFFFF == stored
            }
        }
        _ => true,
    }
}

/// Adds the blocks every inode in use owns.
fn inode_blocks(
    layout: &Layout,
    sb: &[u8],
    groups: &[Group],
    read: &mut ReadDevice,
    owners: &mut Owners,
) -> Result<(), String> {
    let first_inode = u64::from(u32_at(sb, 0x54));
    let size = layout.inode_bytes as usize;
    let mut inodes = Inodes {
        owners,
        attributes: BTreeSet::new(),
    };
    let mut bitmap = vec![0u8; BLOCK as usize];
    let mut part = vec![0u8; 1 << 20];
    for (g, group) in groups.iter().enumerate() {
        if group.flags & BG_INODE_UNINIT != 0 {
            continue;
        }
        read(group.inode_bitmap * BLOCK, &mut bitmap)
            .map_err(|e| format!("group {g}'s inode bitmap could not be read: {e}"))?;
        let count = layout.inodes_per_group;
        if !bitmap_checksum_holds(
            layout,
            &bitmap[..(count / 8) as usize],
            group.inode_bitmap_checksum,
        ) {
            return Err(format!("group {g}'s inode bitmap's checksum does not hold"));
        }
        if clear_bits(&bitmap, count) != group.free_inodes {
            return Err(format!("group {g}'s inode bitmap differs from its count"));
        }
        let used = count - group.itable_unused;
        if (used..count).any(|i| bit(&bitmap, i)) {
            return Err(format!("group {g} uses an inode past those it ever used"));
        }
        let per_part = (part.len() / size) as u64;
        let mut first = 0;
        while first < used {
            let some = (used - first).min(per_part);
            let bytes = &mut part[..some as usize * size];
            read(
                group.inode_table * BLOCK + first * layout.inode_bytes,
                bytes,
            )
            .map_err(|e| format!("group {g}'s inodes could not be read: {e}"))?;
            for (i, inode) in bytes.chunks_exact(size).enumerate() {
                let at = first + i as u64;
                let number = g as u64 * count + at + 1;
                let links = u16_at(inode, 0x1A);
                match (bit(&bitmap, at), links) {
                    (false, 0) => {}
                    (false, _) => return Err(format!("inode {number} is in use and marked free")),
                    (true, 0) if number >= first_inode => {
                        return Err(format!("inode {number} is marked in use and is not"))
                    }
                    (true, _) => inodes
                        .add(inode, read)
                        .map_err(|why| format!("inode {number}: {why}"))?,
                }
            }
            first += some;
        }
    }
    // Inodes with the same attributes share a block.
    for block in inodes.attributes {
        inodes.owners.own(block, 1, false)?;
    }
    Ok(())
}

struct Inodes<'a> {
    owners: &'a mut Owners,
    attributes: BTreeSet<u64>,
}

impl Inodes<'_> {
    fn add(&mut self, inode: &[u8], read: &mut ReadDevice) -> Result<(), String> {
        let flags = u32_at(inode, 0x20);
        if flags & (INODE_EA | INODE_INLINE) != 0 {
            return Err(format!("its flags {flags:#x} are not known"));
        }
        let attributes = u64::from(u32_at(inode, 0x68)) | u64::from(u16_at(inode, 0x76)) << 32;
        if attributes != 0 {
            if attributes >= self.owners.blocks_count {
                return Err("its attributes are outside the file system".into());
            }
            self.attributes.insert(attributes);
            if self.attributes.len() > self.owners.most {
                return Err(too_many(self.owners.most));
            }
        }
        let blocks = &inode[0x28..0x64];
        if flags & INODE_EXTENTS != 0 {
            return self.tree(blocks, None, read);
        }
        let nothing = blocks.iter().all(|&b| b == 0);
        // In 512-byte units, the attributes' block among them.
        let sectors = u64::from(u32_at(inode, 0x1C)) | u64::from(u16_at(inode, 0x74)) << 32;
        let inside = sectors == if attributes != 0 { BLOCK / 512 } else { 0 };
        match u16_at(inode, 0) >> 12 {
            // A pipe, a socket and a device own none.
            0x1 | 0x2 | 0x6 | 0xC => Ok(()),
            // A short link is in the inode.
            0xA if inside => Ok(()),
            // A reserved inode without a use, or an empty file.
            0x0 | 0x4 | 0x8 if nothing => Ok(()),
            kind => Err(format!("its blocks are not in extents (type {kind:#x})")),
        }
    }

    /// Adds the blocks of the extent tree whose node is `node`, at `depth` when it is below
    /// another.
    fn tree(
        &mut self,
        node: &[u8],
        depth: Option<u16>,
        read: &mut ReadDevice,
    ) -> Result<(), String> {
        let (magic, count, most, is) = (
            u16_at(node, 0),
            usize::from(u16_at(node, 2)),
            usize::from(u16_at(node, 4)),
            u16_at(node, 6),
        );
        if magic != EXTENT_MAGIC
            || count > most
            || most > node.len() / 12 - 1
            || is > EXTENT_DEPTH
            || depth.is_some_and(|depth| depth != is)
        {
            return Err("its extent tree is not valid".into());
        }
        for entry in node[12..].chunks_exact(12).take(count) {
            if is == 0 {
                let len = u64::from(u16_at(entry, 4));
                let len = if len > EXTENT_WRITTEN {
                    len - EXTENT_WRITTEN
                } else {
                    len
                };
                let start = u64::from(u32_at(entry, 8)) | u64::from(u16_at(entry, 6)) << 32;
                self.owners.own(start, len, false)?;
                continue;
            }
            let block = u64::from(u32_at(entry, 4)) | u64::from(u16_at(entry, 8)) << 32;
            // A block of two trees, or of one twice, is refused here, before it is read again.
            self.owners.own(block, 1, false)?;
            let mut below = vec![0u8; BLOCK as usize];
            read(block * BLOCK, &mut below)
                .map_err(|e| format!("its extent tree could not be read: {e}"))?;
            self.tree(&below, Some(is - 1), read)?;
        }
        Ok(())
    }
}

/// Sets `len` bits of `bitmap` from `at`.
fn set(bitmap: &mut [u8], at: u64, len: u64) {
    let (mut i, end) = (at, at + len);
    while i < end {
        if i % 8 == 0 && end - i >= 8 {
            bitmap[(i / 8) as usize] = 0xFF;
            i += 8;
        } else {
            bitmap[(i / 8) as usize] |= 1 << (i % 8);
            i += 1;
        }
    }
}

/// How many of the first `count` bits of `bitmap`, a whole number of bytes, are clear.
fn clear_bits(bitmap: &[u8], count: u64) -> u64 {
    let set: u32 = bitmap[..(count / 8) as usize]
        .iter()
        .map(|b| b.count_ones())
        .sum();
    count - u64::from(set)
}

/// Checks every group's block bitmap says what `owned`, in order, says, and adds the blocks it
/// marks free to `ranges`, as `(start, count)`.
fn bitmap_blocks(
    layout: &Layout,
    groups: &[Group],
    owned: &[Owned],
    read: &mut ReadDevice,
    ranges: &mut Vec<(u64, u64)>,
) -> Result<(), String> {
    let mut bitmap = vec![0u8; BLOCK as usize];
    let mut reckoned = vec![0u8; BLOCK as usize];
    // The first of `owned` that reaches into the group or past it.
    let mut next = 0;
    for (g, group) in groups.iter().enumerate() {
        let start = g as u64 * layout.blocks_per_group;
        let count = layout.blocks_per_group.min(layout.blocks_count - start);
        while owned.get(next).is_some_and(|o| o.end() <= start) {
            next += 1;
        }
        reckoned.fill(0);
        // The bits past the group's blocks count as in use.
        set(&mut reckoned, count, 8 * BLOCK - count);
        let uninit = group.flags & BG_BLOCK_UNINIT != 0;
        for o in owned[next..].iter().take_while(|o| o.start < start + count) {
            if uninit && !o.group {
                return Err(format!(
                    "group {g} has a file in it and its block bitmap was never made"
                ));
            }
            let first = o.start.max(start);
            set(
                &mut reckoned,
                first - start,
                o.end().min(start + count) - first,
            );
        }
        if uninit {
            // The kernel makes it from the group's own blocks, as was done here; the count
            // below says whether it finds the same.
            bitmap.copy_from_slice(&reckoned);
        } else {
            read(group.block_bitmap * BLOCK, &mut bitmap)
                .map_err(|e| format!("group {g}'s block bitmap could not be read: {e}"))?;
            if !bitmap_checksum_holds(
                layout,
                &bitmap[..(layout.blocks_per_group / 8) as usize],
                group.block_bitmap_checksum,
            ) {
                return Err(format!("group {g}'s block bitmap's checksum does not hold"));
            }
        }
        if let Some(i) = (0..8 * BLOCK).find(|&i| {
            bitmap[(i / 8) as usize] != reckoned[(i / 8) as usize]
                && bit(&bitmap, i) != bit(&reckoned, i)
        }) {
            return Err(format!(
                "block {} is marked {} and is {}",
                start + i,
                if bit(&bitmap, i) { "in use" } else { "free" },
                if bit(&reckoned, i) {
                    "in use"
                } else {
                    "nobody's"
                }
            ));
        }
        // All bits: those past the group's blocks are set, as was just checked.
        let free = clear_bits(&bitmap, 8 * BLOCK);
        if free != group.free_blocks {
            return Err(format!(
                "group {g}'s block bitmap has {free} free blocks and its descriptor says {}",
                group.free_blocks
            ));
        }
        let mut i = 0;
        while i < count {
            if i % 8 == 0 && bitmap[(i / 8) as usize] == 0xFF {
                i += 8;
                continue;
            }
            let run = (i..count).take_while(|&i| !bit(&bitmap, i)).count() as u64;
            if run > 0 {
                ranges.push((start + i, run));
            }
            i += run.max(1);
        }
    }
    Ok(())
}

/// `ranges` in order, those that touch made one, without empty ones.
fn joined(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    ranges.retain(|(_, len)| *len > 0);
    ranges.sort_unstable();
    let mut joined: Vec<(u64, u64)> = Vec::new();
    for (start, len) in ranges {
        match joined.last_mut() {
            Some((at, l)) if start <= *at + *l => *l = (start + len - *at).max(*l),
            _ => joined.push((start, len)),
        }
    }
    joined
}

/// The last look, with nothing taken from the bitmaps: that no block in `ranges` is owned, but
/// for the inode tables past the inodes in use.
fn check_nobodys(
    layout: &Layout,
    groups: &[Group],
    owned: &[Owned],
    ranges: &[(u64, u64)],
) -> Result<(), String> {
    let mut tables: Vec<(u64, u64)> = groups
        .iter()
        .map(|group| (group.inode_table, layout.used_itable_blocks(group)))
        .collect();
    tables.sort_unstable();
    for o in owned {
        let table = o
            .group
            .then(|| tables.binary_search_by_key(&o.start, |t| t.0).ok())
            .flatten();
        let len = match table {
            Some(t) if o.len == layout.itable_blocks() => tables[t].1,
            _ => o.len,
        };
        // The first range that ends past where it starts.
        let i = ranges.partition_point(|(start, len)| start + len <= o.start);
        if len > 0 && ranges.get(i).is_some_and(|r| r.0 < o.start + len) {
            return Err(format!(
                "block {} is in use and was to be given back",
                o.start
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfr9_a_block_gets_one_owner_and_what_is_remembered_is_bounded() {
        let mut owners = Owners::new(1000, 4);
        owners.own(0, 2, true).unwrap();
        owners.own(10, 10, false).unwrap();
        for (start, len) in [(10, 10), (5, 6), (19, 1), (0, 1000), (12, 2), (1, 1)] {
            let why = owners.own(start, len, true).unwrap_err();
            assert!(why.contains("two owners"), "{start}: {why}");
        }
        for (start, len) in [(999, 2), (1000, 1), (u64::MAX, 2), (30, 0), (0, 1)] {
            let why = owners.own(start, len, false).unwrap_err();
            assert!(why.contains("outside"), "{start}: {why}");
        }
        owners.own(20, 1, false).unwrap();
        owners.own(9, 1, false).unwrap();
        let why = owners.own(500, 1, false).unwrap_err();
        assert!(why.contains("more than 4 pieces"), "{why}");
        assert_eq!(owners.pieces.len(), 4);
    }
}
