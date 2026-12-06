//! `/data`'s inode tables, held by the host's disk file only where ext4 wrote them: what the
//! group descriptors say was never written, and the zeroed tables of an older disk given back
//! once before `/data` is mounted. On a file system laid out here in memory, and on Linux on
//! one mke2fs makes, which e2fsck then checks.

use std::io;

use dsa_guest_channeld::ext4_groups::{
    crc16, crc32c, plan_release, read_layout, release_zeroed_tables, unwritten_bytes, BlockDevice,
    Layout, Released, BG_BLOCK_UNINIT, BG_INODE_UNINIT, BG_INODE_ZEROED, SUPERBLOCK_OFFSET,
};

const BLOCK: u64 = 4096;
const GROUPS: u32 = 8;
const BLOCKS_PER_GROUP: u64 = 32768;
const INODES_PER_GROUP: u64 = 8192;
const INODE_BYTES: u64 = 256;
/// One table: 8192 inodes of 256 bytes, 512 blocks.
const ITABLE_BLOCKS: u64 = INODES_PER_GROUP * INODE_BYTES / BLOCK;

/// A block device held in memory: only the blocks written are kept.
#[derive(Default)]
struct Memory {
    blocks: std::collections::BTreeMap<u64, Vec<u8>>,
    discards: Vec<(u64, u64)>,
    writes: Vec<u64>,
    refuse_discard: bool,
    flushed: bool,
}

impl BlockDevice for Memory {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        for (i, byte) in buf.iter_mut().enumerate() {
            let at = offset + i as u64;
            *byte = self
                .blocks
                .get(&(at / BLOCK))
                .map_or(0, |b| b[(at % BLOCK) as usize]);
        }
        Ok(())
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
        self.writes.push(offset);
        for (i, byte) in buf.iter().enumerate() {
            let at = offset + i as u64;
            self.blocks
                .entry(at / BLOCK)
                .or_insert_with(|| vec![0; BLOCK as usize])[(at % BLOCK) as usize] = *byte;
        }
        Ok(())
    }

    fn discard(&mut self, offset: u64, len: u64) -> io::Result<()> {
        if self.refuse_discard {
            return Err(io::Error::other("Operation not supported"));
        }
        self.discards.push((offset, len));
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushed = true;
        Ok(())
    }
}

/// A file system of eight groups with metadata_csum, its inode tables packed after the
/// descriptors as flex_bg packs them, each group with `used` inodes in use and `flags`.
fn file_system(groups: &[(u64, u16)], clean: bool) -> Memory {
    let mut sb = vec![0u8; 1024];
    let put32 = |b: &mut [u8], at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    let put16 = |b: &mut [u8], at: usize, v: u16| b[at..at + 2].copy_from_slice(&v.to_le_bytes());
    put32(&mut sb, 0x00, GROUPS * INODES_PER_GROUP as u32);
    put32(&mut sb, 0x04, GROUPS * BLOCKS_PER_GROUP as u32);
    put32(&mut sb, 0x14, 0);
    put32(&mut sb, 0x18, 2);
    put32(&mut sb, 0x20, BLOCKS_PER_GROUP as u32);
    put32(&mut sb, 0x28, INODES_PER_GROUP as u32);
    put16(&mut sb, 0x38, 0xEF53);
    put16(&mut sb, 0x3A, if clean { 1 } else { 0 });
    put32(&mut sb, 0x4C, 1);
    put16(&mut sb, 0x58, INODE_BYTES as u16);
    put32(&mut sb, 0x64, 0x0400);
    sb[0x68..0x78].copy_from_slice(b"dsa-test-uuid-16");
    let layout = Layout::parse(&sb).unwrap();
    let mut table = vec![0u8; GROUPS as usize * 32];
    for (g, &(used, flags)) in groups.iter().enumerate() {
        let d = &mut table[g * 32..g * 32 + 32];
        put32(d, 0x08, (16 + g as u64 * ITABLE_BLOCKS) as u32);
        put16(d, 0x12, flags);
        put16(d, 0x1C, (INODES_PER_GROUP - used) as u16);
        let sum = layout.desc_checksum(d, g as u32);
        put16(d, 0x1E, sum);
    }
    let mut disk = Memory::default();
    disk.write_at(SUPERBLOCK_OFFSET, &sb).unwrap();
    disk.write_at(layout.table_offset(), &table).unwrap();
    disk.writes.clear();
    disk
}

#[test]
fn nfr9_the_checksums_are_the_kernels() {
    // The check values of CRC-32C and of CRC-16/ARC over "123456789".
    assert_eq!(crc32c(!0, b"123456789") ^ !0, 0xE306_9283);
    assert_eq!(crc16(0, b"123456789"), 0xBB3D);
}

#[test]
fn nfr9_a_table_never_written_counts_as_not_held() {
    // Group 0 has 20 inodes in use (two blocks of its table), group 1 has inodes once used up
    // to 100 (seven blocks); the other six never had one, and their bitmaps are uninitialized
    // too. Nothing is zeroed.
    let mut groups = vec![(20, 0), (100, BG_BLOCK_UNINIT)];
    groups.resize(GROUPS as usize, (0, BG_INODE_UNINIT | BG_BLOCK_UNINIT));
    let mut disk = file_system(&groups, true);
    let (layout, table) = read_layout(&mut disk).unwrap();
    let never = (ITABLE_BLOCKS - 2) + (ITABLE_BLOCKS - 7) + 1 + 6 * (ITABLE_BLOCKS + 2);
    assert_eq!(unwritten_bytes(&layout, &table), never * BLOCK);
    // A zeroed table is held whole.
    groups[1].1 |= BG_INODE_ZEROED;
    let mut disk = file_system(&groups, true);
    let (layout, table) = read_layout(&mut disk).unwrap();
    let never = (ITABLE_BLOCKS - 2) + 1 + 6 * (ITABLE_BLOCKS + 2);
    assert_eq!(unwritten_bytes(&layout, &table), never * BLOCK);
}

#[test]
fn nfr9_zeroed_tables_are_discarded_past_their_used_inodes_and_lose_the_mark() {
    // An older disk: every table was zeroed after mount (INODE_ZEROED), group 0 has 20
    // inodes in use, the others none.
    let mut groups = vec![(20, BG_INODE_ZEROED)];
    groups.resize(GROUPS as usize, (0, BG_INODE_UNINIT | BG_INODE_ZEROED));
    let mut disk = file_system(&groups, true);
    let (layout, table) = read_layout(&mut disk).unwrap();
    assert_eq!(unwritten_bytes(&layout, &table), 7 * BLOCK);
    let done = release_zeroed_tables(&mut disk).unwrap();
    let bytes = (8 * ITABLE_BLOCKS - 2) * BLOCK;
    assert_eq!(done, Released::Released { groups: 8, bytes });
    // The tables are packed one after another, so the ranges join into one, from past
    // group 0's used inodes to the end of the last table.
    assert_eq!(disk.discards, [((16 + 2) * BLOCK, bytes)]);
    assert!(disk.flushed);
    let (layout, table) = read_layout(&mut disk).unwrap();
    layout.checksums_hold(&table).unwrap();
    for g in 0..GROUPS {
        assert_eq!(layout.group(&table, g).flags & BG_INODE_ZEROED, 0);
    }
    // What was given back now counts as never written.
    assert_eq!(unwritten_bytes(&layout, &table), 7 * BLOCK + bytes);
    // A second boot finds nothing to do.
    disk.discards.clear();
    assert_eq!(release_zeroed_tables(&mut disk).unwrap(), Released::Nothing);
    assert!(disk.discards.is_empty());
}

#[test]
fn nfr9_a_failed_discard_leaves_the_file_system_as_it_was() {
    let groups = vec![(5, BG_INODE_ZEROED); GROUPS as usize];
    let mut disk = file_system(&groups, true);
    disk.refuse_discard = true;
    let why = release_zeroed_tables(&mut disk).unwrap_err();
    assert!(why.contains("no group was changed"), "{why}");
    assert!(disk.writes.is_empty());
}

#[test]
fn nfr9_a_file_system_not_unmounted_cleanly_is_not_changed() {
    let groups = vec![(5, BG_INODE_ZEROED); GROUPS as usize];
    let mut disk = file_system(&groups, false);
    assert!(release_zeroed_tables(&mut disk).is_err());
    assert!(disk.discards.is_empty() && disk.writes.is_empty());
}

#[test]
fn nfr9_descriptors_read_otherwise_than_the_kernel_reads_them_are_not_changed() {
    let groups = vec![(5, BG_INODE_ZEROED); GROUPS as usize];
    let mut disk = file_system(&groups, true);
    // One descriptor's checksum is not the one this reckons.
    let (layout, mut table) = read_layout(&mut disk).unwrap();
    table[3 * 32 + 0x1E] ^= 0xFF;
    let why = plan_release(&layout, &table).unwrap_err();
    assert!(why.contains("group 3"), "{why}");
    disk.write_at(layout.table_offset(), &table).unwrap();
    disk.writes.clear();
    assert!(release_zeroed_tables(&mut disk).is_err());
    assert!(disk.discards.is_empty() && disk.writes.is_empty());
}

/// On a file system mke2fs makes as fs_mgr does (4 KiB blocks, 512-byte inodes), with its
/// tables zeroed as the lazy init thread leaves them: the checksums this reckons are mke2fs's,
/// the release leaves a file system e2fsck finds clean, and its tables then count as never
/// written. Skipped where mke2fs or e2fsck is not installed.
#[cfg(target_os = "linux")]
#[test]
fn nfr9_a_disk_mke2fs_made_is_released_and_stays_clean() {
    use std::fs::{File, OpenOptions};
    use std::os::unix::fs::FileExt;
    use std::os::unix::io::AsRawFd;
    use std::process::Command;

    struct Image(File);
    impl BlockDevice for Image {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            self.0.read_exact_at(buf, offset)
        }
        fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
            self.0.write_all_at(buf, offset)
        }
        fn discard(&mut self, offset: u64, len: u64) -> io::Result<()> {
            // A file's discard is a hole, which reads as zeros, as a discarded block on the
            // host's sparse disk file does.
            let done = unsafe {
                libc::fallocate(
                    self.0.as_raw_fd(),
                    libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
                    offset as libc::off_t,
                    len as libc::off_t,
                )
            };
            if done != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        fn flush(&mut self) -> io::Result<()> {
            self.0.sync_all()
        }
    }

    let found = |tool: &str| Command::new(tool).arg("-V").output().is_ok();
    if !found("mke2fs") || !found("e2fsck") {
        eprintln!("mke2fs or e2fsck is not installed; the real file system is not checked");
        return;
    }
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    for (name, features) in [
        ("metadata_csum", "metadata_csum,64bit"),
        ("uninit_bg", "^metadata_csum,^64bit,uninit_bg"),
    ] {
        let path = dir.join(format!("ext4-groups-{name}-{}.img", std::process::id()));
        let _ = std::fs::remove_file(&path);
        File::create(&path).unwrap().set_len(2 << 30).unwrap();
        let made = Command::new("mke2fs")
            .args([
                "-q", "-F", "-t", "ext4", "-b", "4096", "-I", "512", "-O", features,
            ])
            .args(["-E", "lazy_itable_init=0,nodiscard"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success(), "mke2fs {features}");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let mut image = Image(file);
        let (layout, table) = read_layout(&mut image).unwrap();
        layout.checksums_hold(&table).unwrap();
        assert_eq!(layout.inode_bytes, 512);
        let before = unwritten_bytes(&layout, &table);
        let Released::Released { groups, bytes } = release_zeroed_tables(&mut image).unwrap()
        else {
            panic!("{name}: mke2fs zeroed every table, so there is something to give back");
        };
        assert_eq!(groups, layout.groups, "{name}");
        let (layout, table) = read_layout(&mut image).unwrap();
        assert_eq!(unwritten_bytes(&layout, &table), before + bytes, "{name}");
        drop(image);
        let checked = Command::new("e2fsck")
            .args(["-f", "-n"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            checked.status.success(),
            "{name}: e2fsck found problems:\n{}{}",
            String::from_utf8_lossy(&checked.stdout),
            String::from_utf8_lossy(&checked.stderr)
        );
        let _ = std::fs::remove_file(&path);
    }
}
