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

impl Memory {
    /// The blocks are lost, and read as zeros.
    fn forget(&mut self, offset: u64, len: u64) {
        let blocks = offset / BLOCK..(offset + len) / BLOCK;
        self.blocks.retain(|at, _| !blocks.contains(at));
    }
}

/// What a disk was given, for the states a lost power may leave it in.
#[derive(Clone)]
enum Given {
    Write(u64, Vec<u8>),
    Discard(u64, u64),
    Flush,
}

/// Keeps what `disk` is given.
struct Recorder<'a> {
    disk: &'a mut Memory,
    given: Vec<Given>,
}

impl BlockDevice for Recorder<'_> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.disk.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
        self.given.push(Given::Write(offset, buf.to_vec()));
        self.disk.write_at(offset, buf)
    }

    fn discard(&mut self, offset: u64, len: u64) -> io::Result<()> {
        self.given.push(Given::Discard(offset, len));
        self.disk.discard(offset, len)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.given.push(Given::Flush);
        self.disk.flush()
    }
}

/// Calls `check` with every state that a power lost at any moment may leave of `before`, which was `given`
/// that: all of what came before the last flush, and of what came after it nothing, everything, any one, or
/// all but one.
fn after_a_lost_power(before: impl Fn() -> Memory, given: &[Given], check: impl Fn(Memory)) {
    let state = |kept: &dyn Fn(usize) -> bool| {
        let mut disk = before();
        for (_, one) in given.iter().enumerate().filter(|(n, _)| kept(*n)) {
            match one {
                Given::Write(at, bytes) => disk.write_at(*at, bytes).unwrap(),
                Given::Discard(at, len) => disk.forget(*at, *len),
                Given::Flush => {}
            }
        }
        disk
    };
    for end in 0..=given.len() {
        let flushed = (given[..end].iter())
            .rposition(|one| matches!(one, Given::Flush))
            .map_or(0, |at| at + 1);
        check(state(&|n| n < flushed));
        check(state(&|n| n < end));
        for one in flushed..end {
            check(state(&|n| n < flushed || n == one));
            check(state(&|n| n < end && n != one));
        }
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

/// Groups in [`grown_file_system`]: three descriptor blocks of 128 descriptors (4 KiB blocks of
/// 32-byte descriptors).
const GROWN_GROUPS: u32 = 300;

/// A file system like `/data` on a disk an older DSA made and the guest then grew online: 32-byte
/// descriptors with `uninit_bg` (no 64-bit feature), grown from one descriptor block's groups
/// into `meta_bg` (`s_first_meta_bg` 1), so descriptor block 0 follows the superblock and blocks
/// 1 and 2 are at the start of groups 128 and 256, after a superblock backup where the group has
/// one (every group without `sparse_super`). Group 0 has 20 inodes in use; the groups the growth
/// added have none. Every table was zeroed (`INODE_ZEROED`), as the online resize and the lazy
/// init thread of those builds left them. Returns the disk and where its descriptor blocks are.
fn grown_file_system(sparse_super: bool) -> (Memory, [u64; 3]) {
    let mut sb = vec![0u8; 1024];
    let put32 = |b: &mut [u8], at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    let put16 = |b: &mut [u8], at: usize, v: u16| b[at..at + 2].copy_from_slice(&v.to_le_bytes());
    put32(&mut sb, 0x00, GROWN_GROUPS * INODES_PER_GROUP as u32);
    put32(&mut sb, 0x04, GROWN_GROUPS * BLOCKS_PER_GROUP as u32);
    put32(&mut sb, 0x14, 0);
    put32(&mut sb, 0x18, 2);
    put32(&mut sb, 0x20, BLOCKS_PER_GROUP as u32);
    put32(&mut sb, 0x28, INODES_PER_GROUP as u32);
    put16(&mut sb, 0x38, 0xEF53);
    put16(&mut sb, 0x3A, 1);
    put32(&mut sb, 0x4C, 1);
    put16(&mut sb, 0x58, INODE_BYTES as u16);
    // INCOMPAT_META_BG; RO_COMPAT_GDT_CSUM, and SPARSE_SUPER when asked.
    put32(&mut sb, 0x60, 0x0010);
    put32(&mut sb, 0x64, 0x0010 | u32::from(sparse_super));
    put32(&mut sb, 0x104, 1);
    sb[0x68..0x78].copy_from_slice(b"dsa-test-uuid-16");
    let layout = Layout::parse(&sb).unwrap();
    assert!(layout.meta_bg);
    let mut table = vec![0u8; GROWN_GROUPS as usize * 32];
    for g in 0..GROWN_GROUPS as usize {
        let (used, flags) = if g == 0 {
            (20, BG_INODE_ZEROED)
        } else {
            (0, BG_INODE_UNINIT | BG_INODE_ZEROED)
        };
        let d = &mut table[g * 32..g * 32 + 32];
        // Each group's table a little into the group, past its bitmaps.
        put32(d, 0x08, (g as u64 * BLOCKS_PER_GROUP + 16) as u32);
        put16(d, 0x12, flags);
        put16(d, 0x1C, (INODES_PER_GROUP - used) as u16);
        let sum = layout.desc_checksum(d, g as u32);
        put16(d, 0x1E, sum);
    }
    let backup = u64::from(!sparse_super);
    let places = [
        BLOCK,
        (128 * BLOCKS_PER_GROUP + backup) * BLOCK,
        (256 * BLOCKS_PER_GROUP + backup) * BLOCK,
    ];
    let mut disk = Memory::default();
    disk.write_at(SUPERBLOCK_OFFSET, &sb).unwrap();
    for (n, &at) in places.iter().enumerate() {
        let start = n * BLOCK as usize;
        let end = (start + BLOCK as usize).min(table.len());
        disk.write_at(at, &table[start..end]).unwrap();
    }
    disk.writes.clear();
    (disk, places)
}

#[test]
fn nfr9_a_disk_grown_into_meta_bg_reads_its_descriptors_where_the_kernel_does() {
    for sparse_super in [true, false] {
        let (mut disk, places) = grown_file_system(sparse_super);
        let (layout, table) = read_layout(&mut disk).unwrap();
        assert_eq!(layout.desc_blocks(), 3);
        for (n, &at) in places.iter().enumerate() {
            assert_eq!(layout.desc_block_offset(n as u64), at, "block {n}");
        }
        // Read from the wrong place, the checksums would not hold and group 128 would have no
        // table.
        layout.checksums_hold(&table).unwrap();
        assert_eq!(
            layout.group(&table, 128).inode_table,
            128 * BLOCKS_PER_GROUP + 16
        );
        // Zeroed tables are held; only the inode bitmaps of the 299 groups never used were
        // never written.
        assert_eq!(unwritten_bytes(&layout, &table), 299 * BLOCK);
    }
}

#[test]
fn nfr9_a_disk_grown_into_meta_bg_gives_back_its_zeroed_tables() {
    for sparse_super in [true, false] {
        let (mut disk, places) = grown_file_system(sparse_super);
        let done = release_zeroed_tables(&mut disk).unwrap();
        let bytes = (u64::from(GROWN_GROUPS) * ITABLE_BLOCKS - 2) * BLOCK;
        assert_eq!(
            done,
            Released::Released {
                groups: GROWN_GROUPS,
                bytes
            }
        );
        // Each group's table is a range of its own, the first past group 0's used inodes.
        assert_eq!(disk.discards.len(), GROWN_GROUPS as usize);
        assert_eq!(
            disk.discards[0],
            ((16 + 2) * BLOCK, (ITABLE_BLOCKS - 2) * BLOCK)
        );
        assert_eq!(
            disk.discards[299],
            ((299 * BLOCKS_PER_GROUP + 16) * BLOCK, ITABLE_BLOCKS * BLOCK)
        );
        // The descriptors went back where they came from, and nowhere else: not after the
        // first block, where a table without meta_bg would go on.
        let mut written = disk.writes.clone();
        written.sort_unstable();
        assert_eq!(written, places);
        assert!(disk.flushed);
        let (layout, table) = read_layout(&mut disk).unwrap();
        layout.checksums_hold(&table).unwrap();
        for g in 0..GROWN_GROUPS {
            assert_eq!(
                layout.group(&table, g).flags & BG_INODE_ZEROED,
                0,
                "group {g}"
            );
        }
        // The tables now count as not held, so the use the host is told leaves them out.
        assert_eq!(unwritten_bytes(&layout, &table), 299 * BLOCK + bytes);
        disk.discards.clear();
        assert_eq!(release_zeroed_tables(&mut disk).unwrap(), Released::Nothing);
        assert!(disk.discards.is_empty());
    }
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

/// The one program that reads the partition before the mount: on a clean disk it gives the tables back itself, and
/// has no journal replayed. One that was not unmounted, or in which the kernel found errors, it changes in
/// nothing, and has its journal replayed.
#[test]
fn nfr4_only_a_disk_that_was_not_unmounted_has_its_journal_replayed() {
    let looked = |disk: &mut Memory| {
        let replayed = std::cell::Cell::new(false);
        let ended = dsa_guest_channeld::data_template::run(
            || -> io::Result<io::Empty> { panic!("the partition is not wiped") },
            || Ok(disk),
            || {
                replayed.set(true);
                Ok(())
            },
            &|_| {},
        );
        assert_eq!(ended, 0);
        replayed.get()
    };
    let groups = vec![(5, BG_INODE_ZEROED); GROUPS as usize];
    let mut clean = file_system(&groups, true);
    assert!(!looked(&mut clean));
    assert!(!clean.discards.is_empty() && clean.flushed);
    clean.discards.clear();
    clean.writes.clear();
    assert!(!looked(&mut clean));
    assert!(clean.discards.is_empty() && clean.writes.is_empty());

    let mut recover = file_system(&groups, true);
    // INCOMPAT_RECOVER: the journal holds what is not in its place yet.
    recover
        .write_at(SUPERBLOCK_OFFSET + 0x60, &4u32.to_le_bytes())
        .unwrap();
    recover.writes.clear();
    let mut errors = file_system(&groups, true);
    errors
        .write_at(SUPERBLOCK_OFFSET + 0x3A, &3u16.to_le_bytes())
        .unwrap();
    errors.writes.clear();
    for mut disk in [recover, errors, file_system(&groups, false)] {
        assert!(looked(&mut disk));
        assert!(disk.discards.is_empty() && disk.writes.is_empty());
    }
}

/// The host's power is lost while the tables are given back. What is in use is there, every descriptor is one
/// the kernel takes, and the next start does the rest.
#[test]
fn nfr9_tables_that_a_lost_power_left_half_given_back_lose_nothing_in_use() {
    let used = |disk: &mut Memory| {
        let mut inodes = vec![0; 20 * INODE_BYTES as usize];
        disk.read_at(16 * BLOCK, &mut inodes).unwrap();
        inodes
    };
    let mut groups = vec![(20, BG_INODE_ZEROED)];
    groups.resize(GROUPS as usize, (0, BG_INODE_UNINIT | BG_INODE_ZEROED));
    let before = || {
        let mut disk = file_system(&groups, true);
        disk.write_at(16 * BLOCK, &[0xC3; 20 * INODE_BYTES as usize])
            .unwrap();
        disk
    };
    let mut disk = before();
    let mut recorder = Recorder {
        disk: &mut disk,
        given: Vec::new(),
    };
    release_zeroed_tables(&mut recorder).unwrap();
    let given = recorder.given;
    assert!(given.iter().any(|one| matches!(one, Given::Discard(..))));
    let inodes = used(&mut disk);
    after_a_lost_power(before, &given, |mut left| {
        assert_eq!(used(&mut left), inodes);
        let (layout, table) = read_layout(&mut left).unwrap();
        layout.checksums_hold(&table).unwrap();
        release_zeroed_tables(&mut left).unwrap();
        let (layout, table) = read_layout(&mut left).unwrap();
        for g in 0..GROUPS {
            assert_eq!(layout.group(&table, g).flags & BG_INODE_ZEROED, 0);
        }
        assert_eq!(used(&mut left), inodes);
    });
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
/// written. Skipped where mke2fs or e2fsck is not installed,
/// but not on CI.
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
        assert!(
            std::env::var_os("CI").is_none(),
            "mke2fs or e2fsck is not installed, and on CI this is not skipped"
        );
        eprintln!("mke2fs or e2fsck is not installed; the real file system is not checked");
        return;
    }
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    // The meta_bg ones have 1024 blocks per group, so their 512 groups take several descriptor
    // blocks, each at the start of a group as a grown /data has them.
    for (name, features, groups) in [
        ("metadata_csum", "metadata_csum,64bit", None),
        ("uninit_bg", "^metadata_csum,^64bit,uninit_bg", None),
        (
            "meta_bg",
            "metadata_csum,64bit,meta_bg,^resize_inode",
            Some("1024"),
        ),
        (
            "meta_bg-uninit_bg",
            "^metadata_csum,^64bit,uninit_bg,meta_bg,^resize_inode",
            Some("1024"),
        ),
    ] {
        let path = dir.join(format!("ext4-groups-{name}-{}.img", std::process::id()));
        let _ = std::fs::remove_file(&path);
        File::create(&path).unwrap().set_len(2 << 30).unwrap();
        let made = Command::new("mke2fs")
            .args([
                "-q", "-F", "-t", "ext4", "-b", "4096", "-I", "512", "-O", features,
            ])
            .args(groups.map(|g| ["-g", g]).into_iter().flatten())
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
        if groups.is_some() {
            assert!(layout.meta_bg, "{name}");
            assert!(layout.desc_blocks() > 1, "{name}");
        }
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

/// What the host gives back of a stopped Android's disk file, found on file systems mke2fs
/// makes as Android's does, with files in them: everything it calls free is made zeros, and
/// e2fsck finds nothing wrong and the files read as they did. Skipped where mke2fs, e2fsck or
/// debugfs is not installed, but not on CI.
#[cfg(target_os = "linux")]
#[test]
fn nfr9_what_a_disk_mke2fs_made_does_not_use_can_be_lost() {
    use std::fs::{File, OpenOptions};
    use std::os::unix::fs::FileExt;
    use std::process::Command;

    let found = |tool: &str| Command::new(tool).arg("-V").output().is_ok();
    if !["mke2fs", "e2fsck", "debugfs"].into_iter().all(found) {
        assert!(
            std::env::var_os("CI").is_none(),
            "e2fsprogs is not installed, and on CI this is not skipped"
        );
        eprintln!("e2fsprogs is not installed; the real file system is not checked");
        return;
    }
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("ext4-free-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let files = dir.join("files");
    std::fs::create_dir_all(files.join("folder")).unwrap();
    // As Android's mke2fs.conf has it, so that newer tools add no features of their own.
    let conf = dir.join("mke2fs.conf");
    std::fs::write(
        &conf,
        "[defaults]\n\
         base_features = sparse_super,large_file,filetype,dir_index,ext_attr\n\
         blocksize = 4096\n inode_size = 512\n inode_ratio = 16384\n\
         [fs_types]\n ext4 = {\n\
         features = has_journal,extent,huge_file,dir_nlink,extra_isize,uninit_bg\n }\n",
    )
    .unwrap();
    let long = files.join("long");
    let bytes: Vec<u8> = (0..3_000_001u32).map(|i| (i * 7) as u8).collect();
    std::fs::write(&long, &bytes).unwrap();
    std::fs::write(files.join("folder/short"), "short").unwrap();
    std::fs::write(files.join("empty"), "").unwrap();
    std::os::unix::fs::symlink("folder/short", files.join("link")).unwrap();
    // Whole files in pieces, whose extents take a tree of more than one block.
    {
        let pieces = File::create(files.join("pieces")).unwrap();
        for i in 0..2000u64 {
            pieces.write_all_at(&[1; 4096], i * 8192).unwrap();
        }
    }
    let size = 1u64 << 30;
    for (name, extra) in [
        ("android", &[][..]),
        // As a grown /data: its descriptors in the groups they describe.
        ("grown", &["-O", "meta_bg", "-g", "1024"][..]),
        ("checksums", &["-O", "^uninit_bg,metadata_csum,64bit"][..]),
    ] {
        let path = dir.join(format!("{name}.img"));
        File::create(&path).unwrap().set_len(size).unwrap();
        let made = Command::new("mke2fs")
            .env("MKE2FS_CONFIG", &conf)
            .args(["-q", "-F", "-t", "ext4", "-b", "4096", "-I", "512"])
            .args(["-E", "nodiscard"])
            .args(extra)
            .arg("-d")
            .args([&files, &path])
            .status()
            .unwrap();
        assert!(made.success(), "mke2fs {name}");
        let image = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let free = dsa_ext4::free_space(&mut |at, buf| image.read_exact_at(buf, at), size).unwrap();
        let bytes_free: u64 = free.iter().map(|(_, len)| len).sum();
        assert!(bytes_free > size / 2, "{name}: {bytes_free}");
        // Something else in all of it, as what was deleted leaves.
        for &(at, len) in &free {
            let mut done = 0;
            while done < len {
                let part = (len - done).min(1 << 20);
                image
                    .write_all_at(&vec![0xDE; part as usize], at + done)
                    .unwrap();
                done += part;
            }
        }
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
        for file in ["long", "pieces", "folder/short"] {
            let out = dir.join("out");
            let read = Command::new("debugfs")
                .arg("-R")
                .arg(format!("dump /{file} {}", out.display()))
                .arg(&path)
                .output()
                .unwrap();
            assert!(read.status.success(), "{name}: {file}");
            let (is, was) = (
                std::fs::read(&out).unwrap(),
                std::fs::read(files.join(file)).unwrap(),
            );
            assert!(is == was, "{name}: {file} changed");
            std::fs::remove_file(&out).unwrap();
        }
        std::fs::remove_file(&path).unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}
