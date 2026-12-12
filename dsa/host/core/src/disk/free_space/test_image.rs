//! A disk file for tests: a VHDX with an ext4 inside, in use in places and everywhere else full
//! of what was last written there.

use super::UNIT;
use crate::disk::gpt;
use crate::vhdx::test_image::vhdx_like_qemu_img;

/// One mebibyte.
pub const MIB: usize = 1 << 20;
pub const BLOCK: usize = 4096;
/// Where userdata starts: groups start in the middle of the VHDX's blocks, as on a real disk.
pub const DATA_AT: usize = 2 * MIB;
pub const GROUPS: usize = 8;
/// The blocks of a group: 4 MiB.
pub const GROUP_BLOCKS: usize = 1024;
/// The file system's blocks: the last group is a short one.
pub const BLOCKS: usize = GROUPS * GROUP_BLOCKS - 128;
/// Where a group's bitmaps and inode table are in it: 2048 inodes of 512 bytes.
pub const BLOCK_BITMAP: usize = 2;
pub const INODE_BITMAP: usize = 3;
pub const TABLE: usize = 16;
pub const TABLE_BLOCKS: usize = 256;
pub const INODES: usize = 2048;
/// The inodes of group 0 that were ever used, 3 blocks, and those in use.
pub const EVER_USED: usize = 24;
pub const IN_USE: usize = 20;
/// Where a group's file is in it.
pub const FILE: usize = 512;
pub const FILE_BLOCKS: usize = 256;
/// In group 0: the journal, the extent tree of inode 11, and the attributes of inode 19.
pub const JOURNAL: usize = 800;
pub const JOURNAL_BLOCKS: usize = 64;
pub const TREE: usize = 900;
pub const ATTRIBUTES: usize = 901;
/// The group without a file, whose block bitmap was never made.
pub const EMPTY_GROUP: usize = 6;
/// The group whose file was not written yet.
pub const UNWRITTEN_GROUP: usize = 2;
pub const VHDX_BLOCK: usize = 4 * MIB;
/// Where the superblock is on the virtual disk.
pub const SB: usize = DATA_AT + 1024;

pub fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}
pub fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// Where block `block` of group `g` is on the virtual disk.
pub fn block_at(g: usize, block: usize) -> usize {
    DATA_AT + (g * GROUP_BLOCKS + block) * BLOCK
}

/// Where inode `number`, of group 0, is on the virtual disk.
pub fn inode_at(number: usize) -> usize {
    block_at(0, TABLE) + (number - 1) * 512
}

/// Where group `g`'s descriptor is on the virtual disk.
pub fn desc_at(g: usize) -> usize {
    block_at(0, 1) + g * 32
}

/// Gives every descriptor its checksum.
pub fn checksum_descriptors(disk: &mut [u8]) {
    let layout = dsa_ext4::Layout::parse(&disk[SB..SB + 1024]).unwrap();
    for g in 0..GROUPS {
        let at = desc_at(g);
        let sum = layout.desc_checksum(&disk[at..at + 32], g as u32);
        put16(disk, at + dsa_ext4::DESC_CHECKSUM, sum);
    }
}

/// Which blocks of the file system are in use, its inode tables to their ends.
pub fn in_use() -> Vec<bool> {
    let mut used = vec![false; BLOCKS];
    for g in 0..GROUPS {
        let mut take = |block: usize, count: usize| {
            let at = g * GROUP_BLOCKS + block;
            used[at..at + count].fill(true);
        };
        // The superblock and the descriptors, and their copies.
        if [0, 1, 3, 5, 7].contains(&g) {
            take(0, 2);
        }
        take(BLOCK_BITMAP, 2);
        take(TABLE, TABLE_BLOCKS);
        if g != EMPTY_GROUP {
            take(FILE, FILE_BLOCKS);
        }
        if g == 0 {
            take(JOURNAL, JOURNAL_BLOCKS);
            take(TREE, 2);
        }
    }
    used
}

/// Where on the virtual disk the [`UNIT`]s are that may be given back: those of blocks of the
/// file system that are not in use or of its inode tables that hold no inode ever used.
pub fn free_units() -> Vec<usize> {
    let mut used = in_use();
    for g in 0..GROUPS {
        let held = if g == 0 { EVER_USED * 512 / BLOCK } else { 0 };
        let table = g * GROUP_BLOCKS + TABLE;
        used[table + held..table + TABLE_BLOCKS].fill(false);
    }
    used.chunks_exact(UNIT as usize / BLOCK)
        .enumerate()
        .filter(|(_, unit)| !unit.contains(&true))
        .map(|(i, _)| DATA_AT + i * UNIT as usize)
        .collect()
}

/// How many bytes [`free_units`] are.
pub fn free_bytes() -> u64 {
    free_units().len() as u64 * UNIT
}

/// Makes inode `number` one of `mode` whose blocks are in an extent tree with the one entry
/// `entry`, `depth` above its leaves.
pub fn inode(disk: &mut [u8], number: usize, mode: u16, depth: u16, entry: [u8; 12]) {
    let at = inode_at(number);
    disk[at..at + 512].fill(0);
    put16(disk, at, mode);
    put16(disk, at + 0x1A, 1);
    put32(disk, at + 0x20, 0x0008_0000);
    put16(disk, at + 0x28, 0xF30A);
    put16(disk, at + 0x2A, 1);
    put16(disk, at + 0x2C, 4);
    put16(disk, at + 0x2E, depth);
    disk[at + 0x34..at + 0x40].copy_from_slice(&entry);
}

/// The extent of `len` blocks from `start`, the first of a file.
pub fn extent(start: usize, len: usize) -> [u8; 12] {
    let mut entry = [0; 12];
    put16(&mut entry, 4, len as u16);
    put32(&mut entry, 8, start as u32);
    entry
}

/// Gives the partition table its checksums, and the disk its copy of it at its end.
pub fn seal_partitions(disk: &mut [u8]) {
    let sum = gpt::crc32(&disk[1024..1536]);
    put32(disk, 512 + 88, sum);
    let mut header = disk[512..1024].to_vec();
    let last = disk.len() / 512 - 1;
    let mut put = |at: usize, lba: usize, copy: usize, entries: usize| {
        header[24..32].copy_from_slice(&(lba as u64).to_le_bytes());
        header[32..40].copy_from_slice(&(copy as u64).to_le_bytes());
        header[72..80].copy_from_slice(&(entries as u64).to_le_bytes());
        put32(&mut header, 16, 0);
        let sum = gpt::crc32(&header[..92]);
        put32(&mut header, 16, sum);
        disk[at..at + 512].copy_from_slice(&header);
    };
    put(512, 1, last, 2);
    put(last * 512, last, 1, last - 1);
    disk.copy_within(1024..1536, (last - 1) * 512);
}

/// A virtual disk with a userdata partition: an ext4 as Android makes it (`uninit_bg`, without
/// `metadata_csum`), unmounted cleanly.
pub fn disk() -> Vec<u8> {
    let mut disk = vec![0u8; 40 * MIB];
    disk[512..520].copy_from_slice(b"EFI PART");
    put32(&mut disk, 512 + 8, 0x0001_0000);
    put32(&mut disk, 512 + 12, 92);
    let usable = [3u64, (40 * MIB) as u64 / 512 - 3];
    disk[512 + 40..512 + 48].copy_from_slice(&usable[0].to_le_bytes());
    disk[512 + 48..512 + 56].copy_from_slice(&usable[1].to_le_bytes());
    put32(&mut disk, 512 + 80, 4);
    put32(&mut disk, 512 + 84, 128);
    disk[1024..1040].fill(0xAF);
    let (first, last) = (DATA_AT as u64 / 512, (38 * MIB) as u64 / 512 - 1);
    disk[1024 + 32..1024 + 40].copy_from_slice(&first.to_le_bytes());
    disk[1024 + 40..1024 + 48].copy_from_slice(&last.to_le_bytes());
    for (i, unit) in "userdata".encode_utf16().enumerate() {
        put16(&mut disk, 1024 + 56 + i * 2, unit);
    }
    seal_partitions(&mut disk);

    // Everywhere, something deleted.
    disk[block_at(0, 1)..block_at(0, BLOCKS)].fill(0xDE);
    disk[block_at(0, 1)..block_at(0, 2)].fill(0);
    let free_blocks: usize = (0..GROUPS).map(|g| group(&mut disk, g)).sum();
    inodes(&mut disk);

    put32(&mut disk, SB, (GROUPS * INODES) as u32);
    put32(&mut disk, SB + 0x04, BLOCKS as u32);
    put32(&mut disk, SB + 0x0C, free_blocks as u32);
    put32(&mut disk, SB + 0x10, (GROUPS * INODES - IN_USE) as u32);
    put32(&mut disk, SB + 0x18, 2);
    put32(&mut disk, SB + 0x20, GROUP_BLOCKS as u32);
    put32(&mut disk, SB + 0x28, INODES as u32);
    put16(&mut disk, SB + 0x38, 0xEF53);
    put16(&mut disk, SB + 0x3A, 1);
    put32(&mut disk, SB + 0x4C, 1);
    put32(&mut disk, SB + 0x54, 11);
    put16(&mut disk, SB + 0x58, 512);
    // A journal; file types and extents; sparse superblocks and uninit_bg.
    put32(&mut disk, SB + 0x5C, 0x0004);
    put32(&mut disk, SB + 0x60, 0x0042);
    put32(&mut disk, SB + 0x64, 0x0011);
    disk[SB + 0x68..SB + 0x78].copy_from_slice(b"dsa-test-uuid-16");
    put32(&mut disk, SB + 0xE0, 8);
    checksum_descriptors(&mut disk);
    disk
}

/// Makes group `g`'s descriptor, block bitmap and file, and returns how many blocks are free.
fn group(disk: &mut [u8], g: usize) -> usize {
    let first = g * GROUP_BLOCKS;
    let used = in_use();
    let used = &used[first..(first + GROUP_BLOCKS).min(BLOCKS)];
    // Those past the group's end count as in use.
    let mut bitmap = vec![0xFFu8; BLOCK];
    for (i, _) in used.iter().enumerate().filter(|(_, used)| !**used) {
        bitmap[i / 8] &= !(1 << (i % 8));
    }
    if g != EMPTY_GROUP {
        let at = block_at(g, BLOCK_BITMAP);
        disk[at..at + BLOCK].copy_from_slice(&bitmap);
        disk[block_at(g, FILE)..block_at(g, FILE + FILE_BLOCKS)].fill(0xF1 + g as u8);
    }
    let free = used.iter().filter(|used| !**used).count();
    let (free_inodes, unused) = match g {
        0 => (INODES - IN_USE, INODES - EVER_USED),
        _ => (INODES, INODES),
    };
    let flags = match g {
        0 => 0,
        EMPTY_GROUP => dsa_ext4::BG_INODE_UNINIT | dsa_ext4::BG_BLOCK_UNINIT,
        _ => dsa_ext4::BG_INODE_UNINIT,
    };
    let at = desc_at(g);
    put32(disk, at, (first + BLOCK_BITMAP) as u32);
    put32(disk, at + 4, (first + INODE_BITMAP) as u32);
    put32(disk, at + 8, (first + TABLE) as u32);
    put16(disk, at + 0x0C, free as u16);
    put16(disk, at + 0x0E, free_inodes as u16);
    put16(disk, at + 0x12, flags);
    put16(disk, at + 0x1C, unused as u16);
    free
}

/// Makes the inodes, all of group 0.
fn inodes(disk: &mut [u8]) {
    let at = block_at(0, INODE_BITMAP);
    disk[at..at + BLOCK].fill(0xFF);
    disk[at..at + INODES / 8].fill(0);
    disk[at..at + 3].copy_from_slice(&[0xFF, 0xFF, 0x0F]);
    disk[inode_at(1)..inode_at(EVER_USED) + 512].fill(0);
    inode(disk, 8, 0x8180, 0, extent(JOURNAL, JOURNAL_BLOCKS));
    // The journal's superblock, with nothing in the journal.
    let journal = block_at(0, JOURNAL);
    disk[journal..journal + 1024].fill(0);
    disk[journal..journal + 4].copy_from_slice(&0xC03B_3998u32.to_be_bytes());
    disk[journal + 4..journal + 8].copy_from_slice(&4u32.to_be_bytes());
    // Each group's file: inodes 11 to 18. Group 0's is found through a block of its tree.
    for g in 0..GROUPS {
        let start = g * GROUP_BLOCKS + FILE;
        match g {
            0 => {
                let mut index = [0; 12];
                put32(&mut index, 4, TREE as u32);
                inode(disk, 11, 0x81A4, 1, index);
                let tree = block_at(0, TREE);
                disk[tree..tree + BLOCK].fill(0);
                put16(disk, tree, 0xF30A);
                put16(disk, tree + 2, 1);
                put16(disk, tree + 4, 340);
                disk[tree + 12..tree + 24].copy_from_slice(&extent(start, FILE_BLOCKS));
            }
            EMPTY_GROUP => {
                // An empty file.
                let at = inode_at(11 + g);
                put16(disk, at, 0x81A4);
                put16(disk, at + 0x1A, 1);
            }
            UNWRITTEN_GROUP => {
                let unwritten = extent(start, 32768 + FILE_BLOCKS);
                inode(disk, 11 + g, 0x81A4, 0, unwritten);
            }
            _ => inode(disk, 11 + g, 0x81A4, 0, extent(start, FILE_BLOCKS)),
        }
    }
    // Two short links with the same attributes.
    for number in [19, 20] {
        let at = inode_at(number);
        put16(disk, at, 0xA1FF);
        put16(disk, at + 0x1A, 1);
        put32(disk, at + 0x1C, 8);
        disk[at + 0x28..at + 0x2D].copy_from_slice(b"/data");
        put32(disk, at + 0x68, ATTRIBUTES as u32);
    }
}

/// `disk` in a VHDX.
pub fn vhdx(disk: &[u8]) -> Vec<u8> {
    vhdx_like_qemu_img(disk, VHDX_BLOCK)
}
