//! A disk file for tests: a VHDX with an ext4 inside, whose inode tables hold zeros.

use super::UNIT;
use crate::vhdx::test_image::vhdx_like_qemu_img;

/// One kibibyte.
pub const KIB: usize = 1 << 10;
/// One mebibyte.
pub const MIB: usize = 1 << 20;
pub const BLOCK: usize = 4096;
/// Where userdata starts: groups start in the middle of the VHDX's blocks, as on a real disk.
pub const DATA_AT: usize = 2 * MIB;
pub const GROUPS: usize = 8;
pub const GROUP: usize = 4 * MIB;
/// Each group's inode table: 2048 inodes of 512 bytes, 64 KiB into the group.
pub const TABLE_IN_GROUP: usize = 64 * KIB;
pub const TABLE: usize = MIB;
pub const INODES: u16 = 2048;
pub const VHDX_BLOCK: usize = 4 * MIB;
/// Group 0 has 16 inodes in use, so its first unit is not looked at.
pub const UNUSED: u64 = (GROUPS * TABLE) as u64 - UNIT;
/// Where the superblock is on the virtual disk.
pub const SB: usize = DATA_AT + 1024;

pub fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}
pub fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// Where group `g`'s inode table is on the virtual disk.
pub fn table_at(g: usize) -> usize {
    DATA_AT + g * GROUP + TABLE_IN_GROUP
}

/// Where group `g`'s descriptor is on the virtual disk.
pub fn desc_at(g: usize) -> usize {
    DATA_AT + BLOCK + g * 32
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

/// A virtual disk with a userdata partition: an ext4 with `uninit_bg` of eight groups, whose
/// descriptors have lost their `INODE_ZEROED` marks, with something in every group.
pub fn disk() -> Vec<u8> {
    let mut disk = vec![0u8; 40 * MIB];
    disk[512..520].copy_from_slice(b"EFI PART");
    disk[512 + 72..512 + 80].copy_from_slice(&2u64.to_le_bytes());
    put32(&mut disk, 512 + 80, 4);
    put32(&mut disk, 512 + 84, 128);
    disk[1024..1040].fill(0xAF);
    let (first, last) = (DATA_AT as u64 / 512, (38 * MIB) as u64 / 512 - 1);
    disk[1024 + 32..1024 + 40].copy_from_slice(&first.to_le_bytes());
    disk[1024 + 40..1024 + 48].copy_from_slice(&last.to_le_bytes());
    for (i, unit) in "userdata".encode_utf16().enumerate() {
        put16(&mut disk, 1024 + 56 + i * 2, unit);
    }
    put32(&mut disk, SB + 0x04, (GROUPS * GROUP / BLOCK) as u32);
    put32(&mut disk, SB + 0x18, 2);
    put32(&mut disk, SB + 0x20, (GROUP / BLOCK) as u32);
    put32(&mut disk, SB + 0x28, u32::from(INODES));
    put16(&mut disk, SB + 0x38, 0xEF53);
    put16(&mut disk, SB + 0x3A, 1);
    put32(&mut disk, SB + 0x4C, 1);
    put16(&mut disk, SB + 0x58, 512);
    put32(&mut disk, SB + 0x64, 0x0010);
    disk[SB + 0x68..SB + 0x78].copy_from_slice(b"dsa-test-uuid-16");
    for g in 0..GROUPS {
        let at = desc_at(g);
        let table = ((g * GROUP + TABLE_IN_GROUP) / BLOCK) as u32;
        put32(&mut disk, at + 8, table);
        let unused = if g == 0 { INODES - 16 } else { INODES };
        put16(&mut disk, at + 0x1C, unused);
        put16(&mut disk, at + 0x12, u16::from(g != 0));
        // The group's bitmaps, and a file.
        let group = DATA_AT + g * GROUP;
        disk[group + 8 * KIB..group + 16 * KIB].fill(0xB1);
        disk[group + 2 * MIB..group + 3 * MIB].fill(0xF1 + g as u8);
    }
    disk[table_at(0)..table_at(0) + 16 * 512].fill(0x11);
    checksum_descriptors(&mut disk);
    disk
}

/// `disk` in a VHDX.
pub fn vhdx(disk: &[u8]) -> Vec<u8> {
    vhdx_like_qemu_img(disk, VHDX_BLOCK)
}
