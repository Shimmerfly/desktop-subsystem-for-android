//! A new `/data` made small: the image's 8 GiB ext4 laid on a wiped partition, never on a partition with anything on it, with a UUID of
//! its own. On a file system laid out here in memory, and on Linux on one mke2fs makes, which
//! e2fsck then checks.

use std::cell::Cell;
use std::io;

use dsa_guest_channeld::data_template::{is_wiped, lay_template, run, WIPED_PROBE};
use dsa_guest_channeld::ext4_groups::{
    plan_release, read_layout, BlockDevice, Layout, SUPERBLOCK_OFFSET,
};

const BLOCK: u64 = 4096;
const BLOCKS_PER_GROUP: u64 = 32768;
const GROUPS: u64 = 4;
const INODES_PER_GROUP: u32 = 8192;
const TEMPLATE_UUID: &[u8; 16] = b"dsa-template-uid";
/// A block device held in memory: only the blocks written are kept.
struct Memory {
    blocks: std::collections::BTreeMap<u64, Vec<u8>>,
    size: u64,
    writes: Vec<(u64, usize)>,
}

impl Memory {
    fn new(size: u64) -> Memory {
        Memory {
            blocks: Default::default(),
            size,
            writes: Vec::new(),
        }
    }

    fn bytes(&mut self, offset: u64, len: usize) -> Vec<u8> {
        let mut buf = vec![0u8; len];
        self.read_at(offset, &mut buf).unwrap();
        buf
    }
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
        self.writes.push((offset, buf.len()));
        for (i, byte) in buf.iter().enumerate() {
            let at = offset + i as u64;
            self.blocks
                .entry(at / BLOCK)
                .or_insert_with(|| vec![0; BLOCK as usize])[(at % BLOCK) as usize] = *byte;
        }
        Ok(())
    }

    fn discard(&mut self, _offset: u64, _len: u64) -> io::Result<()> {
        panic!("laying the template discards nothing");
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn size(&mut self) -> io::Result<u64> {
        Ok(self.size)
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

fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// A superblock like the template's: 4 KiB blocks, 512-byte inodes, `uninit_bg` and
/// `sparse_super` (Android's mke2fs.conf), `GROUPS` groups. `group` is the group a backup is in.
fn superblock(group: u16) -> Vec<u8> {
    let mut sb = vec![0u8; 1024];
    put32(&mut sb, 0x00, GROUPS as u32 * INODES_PER_GROUP);
    put32(&mut sb, 0x04, (GROUPS * BLOCKS_PER_GROUP) as u32);
    put32(&mut sb, 0x14, 0);
    put32(&mut sb, 0x18, 2);
    put32(&mut sb, 0x20, BLOCKS_PER_GROUP as u32);
    put32(&mut sb, 0x28, INODES_PER_GROUP);
    put16(&mut sb, 0x38, 0xEF53);
    put16(&mut sb, 0x3A, 1);
    put32(&mut sb, 0x4C, 1);
    put16(&mut sb, 0x58, 512);
    put16(&mut sb, 0x5A, group);
    put32(&mut sb, 0x64, 0x0010 | 0x0001);
    sb[0x68..0x78].copy_from_slice(TEMPLATE_UUID);
    sb
}

/// The template's first block and its descriptor block.
fn template_blocks() -> (Vec<u8>, Vec<u8>) {
    let sb = superblock(0);
    let layout = Layout::parse(&sb).unwrap();
    let mut first = vec![0u8; BLOCK as usize];
    first[1024..2048].copy_from_slice(&sb);
    let mut table = vec![0u8; BLOCK as usize];
    for g in 0..GROUPS as usize {
        let d = &mut table[g * 32..g * 32 + 32];
        put32(d, 0x08, (g as u64 * BLOCKS_PER_GROUP + 40) as u32);
        put16(d, 0x12, if g == 0 { 0x0004 } else { 0x0001 | 0x0002 });
        put16(
            d,
            0x1C,
            INODES_PER_GROUP as u16 - if g == 0 { 11 } else { 0 },
        );
        let sum = layout.desc_checksum(d, g as u32);
        put16(d, 0x1E, sum);
    }
    (first, table)
}

/// A chunk of a sparse image.
enum Chunk {
    Raw(Vec<u8>),
    Fill(u64, [u8; 4]),
    Skip(u64),
}

fn sparse(chunks: &[Chunk]) -> Vec<u8> {
    let mut body = Vec::new();
    let mut blocks = 0u64;
    for chunk in chunks {
        let (kind, count, data): (u16, u64, Vec<u8>) = match chunk {
            Chunk::Raw(bytes) => (0xCAC1, bytes.len() as u64 / BLOCK, bytes.clone()),
            Chunk::Fill(count, pattern) => (0xCAC2, *count, pattern.to_vec()),
            Chunk::Skip(count) => (0xCAC3, *count, Vec::new()),
        };
        body.extend_from_slice(&kind.to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&(count as u32).to_le_bytes());
        body.extend_from_slice(&(12 + data.len() as u32).to_le_bytes());
        body.extend_from_slice(&data);
        blocks += count;
    }
    let mut out = Vec::new();
    out.extend_from_slice(&0xED26_FF3Au32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&28u16.to_le_bytes());
    out.extend_from_slice(&12u16.to_le_bytes());
    out.extend_from_slice(&(BLOCK as u32).to_le_bytes());
    out.extend_from_slice(&(blocks as u32).to_le_bytes());
    out.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// Where the template's "journal" is: 64 blocks of zeros, which mke2fs writes and img2simg
/// keeps as a fill chunk.
const JOURNAL: u64 = 1000;
const JOURNAL_BLOCKS: u64 = 64;

/// The template: the first block, the descriptors, the backups in groups 1 and 3, the journal
/// as zeros, and the rest left out.
fn template() -> Vec<u8> {
    let (first, table) = template_blocks();
    fn skip_to(chunks: &mut Vec<Chunk>, at: &mut u64, to: u64) {
        if to > *at {
            chunks.push(Chunk::Skip(to - *at));
            *at = to;
        }
    }
    let mut chunks = vec![Chunk::Raw([first, table.clone()].concat())];
    let mut at = 2;
    skip_to(&mut chunks, &mut at, JOURNAL);
    chunks.push(Chunk::Fill(JOURNAL_BLOCKS, [0; 4]));
    at += JOURNAL_BLOCKS;
    for group in [1u16, 3] {
        let start = u64::from(group) * BLOCKS_PER_GROUP;
        skip_to(&mut chunks, &mut at, start);
        let mut backup = vec![0u8; BLOCK as usize];
        backup[..1024].copy_from_slice(&superblock(group));
        chunks.push(Chunk::Raw([backup, table.clone()].concat()));
        at += 2;
    }
    skip_to(&mut chunks, &mut at, GROUPS * BLOCKS_PER_GROUP);
    sparse(&chunks)
}

fn uuid_at(device: &mut Memory, offset: u64) -> Vec<u8> {
    device.bytes(offset + 0x68, 16)
}

#[test]
fn nfr9_a_wiped_data_gets_the_template() {
    let mut device = Memory::new(1 << 40);
    let laid = lay_template(
        &mut device,
        1 << 40,
        &mut template().as_slice(),
        *b"0123456789abcdef",
    )
    .unwrap();
    assert_eq!(laid.fs_bytes, GROUPS * BLOCKS_PER_GROUP * BLOCK);
    // What the file system holds is written, nothing of the size it is or the partition's.
    assert!(laid.written_bytes < 64 << 10, "{}", laid.written_bytes);
    // fs_mgr then finds a file system, not a wiped partition, and the kernel reads it.
    assert!(!is_wiped(&device.bytes(0, WIPED_PROBE)));
    let (layout, table) = read_layout(&mut device).unwrap();
    assert_eq!(layout.blocks_count, GROUPS * BLOCKS_PER_GROUP);
    assert_eq!(layout.inode_bytes, 512);
    layout.checksums_hold(&table).unwrap();
    // The superblock is the last thing written, so a template cut short leaves the partition
    // wiped.
    assert_eq!(device.writes.last(), Some(&(0, BLOCK as usize)));
}

#[test]
fn nfr9_the_template_gets_a_new_uuid_and_checksums() {
    let mut device = Memory::new(1 << 40);
    let uuid = *b"0123456789abcdef";
    lay_template(&mut device, 1 << 40, &mut template().as_slice(), uuid).unwrap();
    assert_eq!(uuid_at(&mut device, SUPERBLOCK_OFFSET), uuid);
    let (layout, table) = read_layout(&mut device).unwrap();
    // The descriptors carry checksums for the new UUID (uninit_bg checksums it into each).
    layout.checksums_hold(&table).unwrap();
    let (_, template_table) = template_blocks();
    assert_ne!(table, template_table[..table.len()]);
    // The backups carry the new UUID and the same descriptors.
    for group in [1u64, 3] {
        let start = group * BLOCKS_PER_GROUP * BLOCK;
        assert_eq!(uuid_at(&mut device, start), uuid, "group {group}");
        assert_eq!(
            device.bytes(start + BLOCK, table.len()),
            table,
            "group {group}"
        );
        // Each backup keeps its own group number.
        assert_eq!(device.bytes(start + 0x5A, 2), (group as u16).to_le_bytes());
    }
    // Every install gets its own.
    let mut other = Memory::new(1 << 40);
    run(
        || Ok(io::Cursor::new(template())),
        || Ok(&mut other),
        || Ok(()),
        &|_| {},
    );
    let second = uuid_at(&mut other, SUPERBLOCK_OFFSET);
    assert_ne!(second, TEMPLATE_UUID.to_vec());
    assert_ne!(second, uuid.to_vec());
    let (layout, table) = read_layout(&mut other).unwrap();
    layout.checksums_hold(&table).unwrap();
}

#[test]
fn nfr9_the_templates_zeros_are_written_only_where_the_partition_is_not_zero() {
    // A fresh disk reads as zeros: the journal costs the host's disk file nothing.
    let mut fresh = Memory::new(1 << 40);
    lay_template(&mut fresh, 1 << 40, &mut template().as_slice(), [7; 16]).unwrap();
    let journal = JOURNAL * BLOCK..(JOURNAL + JOURNAL_BLOCKS) * BLOCK;
    assert!(!fresh
        .writes
        .iter()
        .any(|&(at, len)| at < journal.end && at + len as u64 > journal.start));
    // A partition Android wiped by its first block keeps old data past it: that is zeroed.
    let mut reused = Memory::new(1 << 40);
    reused
        .write_at(journal.start + 5 * BLOCK, &[0xA5; 100])
        .unwrap();
    reused.writes.clear();
    lay_template(&mut reused, 1 << 40, &mut template().as_slice(), [7; 16]).unwrap();
    assert!(reused
        .bytes(journal.start, (JOURNAL_BLOCKS * BLOCK) as usize)
        .iter()
        .all(|&b| b == 0));
}

#[test]
fn nfr9_a_formatted_data_is_never_written() {
    let mut device = Memory::new(1 << 40);
    lay_template(&mut device, 1 << 40, &mut template().as_slice(), [7; 16]).unwrap();
    // As a start before left it: no inode table is marked as zeroed.
    let (layout, table) = read_layout(&mut device).unwrap();
    let release = plan_release(&layout, &table).unwrap().unwrap();
    device
        .write_at(layout.table_offset(), &release.table)
        .unwrap();
    device.writes.clear();
    let opened = Cell::new(false);
    let lines = std::sync::Mutex::new(Vec::new());
    assert_eq!(
        run(
            || {
                opened.set(true);
                Ok(io::Cursor::new(template()))
            },
            || Ok(&mut device),
            || panic!("a clean file system has no journal to replay"),
            &|line| lines.lock().unwrap().push(line.to_string()),
        ),
        0
    );
    assert!(!opened.get(), "the template is not even opened");
    assert!(device.writes.is_empty());
    assert!(
        lines.lock().unwrap().is_empty(),
        "every boot comes here quietly"
    );
    // Anything at all in the first 4 KiB is a partition fs_mgr would not format either.
    let mut device = Memory::new(1 << 40);
    device.write_at(4095, &[1]).unwrap();
    device.writes.clear();
    run(
        || Ok(io::Cursor::new(template())),
        || Ok(&mut device),
        || Ok(()),
        &|_| {},
    );
    assert!(device.writes.is_empty());
}

#[test]
fn nfr9_a_wiped_partition_reads_as_fs_mgr_reads_it() {
    assert!(is_wiped(&[0; WIPED_PROBE]));
    assert!(is_wiped(&[0xFF; WIPED_PROBE]));
    let mut mixed = [0u8; WIPED_PROBE];
    mixed[WIPED_PROBE - 1] = 0xFF;
    assert!(!is_wiped(&mixed));
}

#[test]
fn nfr9_a_template_that_does_not_fit_leaves_the_partition_wiped() {
    let mut device = Memory::new(GROUPS * BLOCKS_PER_GROUP * BLOCK - BLOCK);
    let lines = std::sync::Mutex::new(Vec::new());
    run(
        || Ok(io::Cursor::new(template())),
        || Ok(&mut device),
        || Ok(()),
        &|line| lines.lock().unwrap().push(line.to_string()),
    );
    assert!(device.writes.is_empty());
    assert!(lines.lock().unwrap()[0].contains("formats it whole"));
    // One cut short leaves the first block unwritten, so fs_mgr still finds it wiped.
    let mut cut = template();
    cut.truncate(cut.len() - 10);
    let mut device = Memory::new(1 << 40);
    assert!(lay_template(&mut device, 1 << 40, &mut cut.as_slice(), [7; 16]).is_err());
    assert!(is_wiped(&device.bytes(0, WIPED_PROBE)));
}

/// On a file system mke2fs makes with the template's arguments (4 KiB blocks, 512-byte
/// inodes, Android's features, a 128 MiB journal, lazy inode tables), made sparse here as
/// img2simg makes it: laid on a partition, it gets a new UUID and e2fsck finds it clean.
/// Skipped where mke2fs or e2fsck is not installed,
/// but not on CI.
#[cfg(target_os = "linux")]
#[test]
fn nfr9_a_template_mke2fs_made_is_laid_and_stays_clean() {
    use std::fs::{File, OpenOptions};
    use std::io::Read;
    use std::os::unix::fs::FileExt;
    use std::process::Command;

    struct Image(File);
    impl BlockDevice for Image {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            self.0.read_exact_at(buf, offset)
        }
        fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
            self.0.write_all_at(buf, offset)
        }
        fn discard(&mut self, _offset: u64, _len: u64) -> io::Result<()> {
            unreachable!()
        }
        fn flush(&mut self) -> io::Result<()> {
            self.0.sync_all()
        }
        fn size(&mut self) -> io::Result<u64> {
            Ok(self.0.metadata()?.len())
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
    let raw = dir.join(format!("data-template-{}.raw", std::process::id()));
    let partition = dir.join(format!("data-template-{}.part", std::process::id()));
    let _ = std::fs::remove_file(&raw);
    let _ = std::fs::remove_file(&partition);
    let fs_bytes: u64 = 1 << 30;
    File::create(&raw).unwrap().set_len(fs_bytes).unwrap();
    let made = Command::new("mke2fs")
        .args(["-q", "-F", "-t", "ext4", "-b", "4096", "-I", "512"])
        .args(["-O", "^metadata_csum,^64bit,^flex_bg,uninit_bg"])
        .args(["-J", "size=128", "-E", "lazy_itable_init=1,nodiscard"])
        .arg(&raw)
        .status()
        .unwrap();
    assert!(made.success());
    // Sparse as img2simg makes it: blocks of one repeated word a fill, holes left out, the rest
    // as data.
    let mut chunks = Vec::new();
    let mut file = File::open(&raw).unwrap();
    let mut block = vec![0u8; BLOCK as usize];
    for _ in 0..fs_bytes / BLOCK {
        file.read_exact(&mut block).unwrap();
        let word = [block[0], block[1], block[2], block[3]];
        let filled = block.chunks(4).all(|w| w == word);
        match chunks.last_mut() {
            Some(Chunk::Fill(count, last)) if filled && *last == word => *count += 1,
            _ if filled => chunks.push(Chunk::Fill(1, word)),
            _ => chunks.push(Chunk::Raw(block.clone())),
        }
    }
    let image = sparse(&chunks);
    let template_uuid = {
        let mut sb = vec![0u8; 1024];
        file.read_exact_at(&mut sb, SUPERBLOCK_OFFSET).unwrap();
        sb[0x68..0x78].to_vec()
    };
    // The partition is larger than the file system, as /data's is.
    File::create(&partition)
        .unwrap()
        .set_len(4 * fs_bytes)
        .unwrap();
    let mut device = Image(
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&partition)
            .unwrap(),
    );
    let laid = run(
        || Ok(io::Cursor::new(image)),
        || Ok(&mut device),
        || Ok(()),
        &|line| eprintln!("{line}"),
    );
    assert_eq!(laid, 0);
    let (layout, table) = read_layout(&mut device).unwrap();
    layout.checksums_hold(&table).unwrap();
    assert_eq!(layout.blocks_count * layout.block_bytes, fs_bytes);
    let mut sb = vec![0u8; 1024];
    device.read_at(SUPERBLOCK_OFFSET, &mut sb).unwrap();
    assert_ne!(sb[0x68..0x78].to_vec(), template_uuid);
    drop(device);
    let checked = Command::new("e2fsck")
        .args(["-f", "-n"])
        .arg(&partition)
        .output()
        .unwrap();
    assert!(
        checked.status.success(),
        "e2fsck found problems:\n{}{}",
        String::from_utf8_lossy(&checked.stdout),
        String::from_utf8_lossy(&checked.stderr)
    );
    let _ = std::fs::remove_file(&raw);
    let _ = std::fs::remove_file(&partition);
}

#[test]
fn nfr9_a_new_data_is_the_template_whatever_its_volume() {
    // A wiped /data, as large as a 1 TiB
    // volume, gets the template, with the template's journal and inode tables, and
    // dsa-channeld --data-fill grows it to its partition once it is mounted.
    let mut device = Memory::new(1 << 40);
    let lines = std::sync::Mutex::new(Vec::new());
    run(
        || Ok(io::Cursor::new(template())),
        || Ok(&mut device),
        || Ok(()),
        &|line| lines.lock().unwrap().push(line.to_string()),
    );
    let (layout, table) = read_layout(&mut device).unwrap();
    assert_eq!(layout.blocks_count, GROUPS * BLOCKS_PER_GROUP);
    layout.checksums_hold(&table).unwrap();
    let lines = lines.into_inner().unwrap();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].starts_with("disk: laid a "), "{}", lines[0]);
    // A partition with anything on it is never written there either.
    let mut device = Memory::new(1 << 40);
    device.write_at(0, &[1]).unwrap();
    device.writes.clear();
    run(
        || Ok(io::Cursor::new(template())),
        || Ok(&mut device),
        || Ok(()),
        &|_| {},
    );
    assert!(device.writes.is_empty());
}

/// The host's power is lost while the template is laid. The next start finds the partition wiped, and lays it
/// anew, or finds all of the file system.
#[test]
fn nfr9_a_template_that_a_lost_power_cut_is_laid_again_or_is_whole() {
    // A partition that was wiped by its first block alone, as fs_mgr's own wipe leaves it.
    let before = || {
        let mut disk = Memory::new(1 << 40);
        disk.write_at((JOURNAL + 5) * BLOCK, &[0xA5; 100]).unwrap();
        disk.write_at(BLOCK, &[0x5A; 64]).unwrap();
        disk
    };
    let mut disk = before();
    let mut recorder = Recorder {
        disk: &mut disk,
        given: Vec::new(),
    };
    lay_template(&mut recorder, 1 << 40, &mut template().as_slice(), [7; 16]).unwrap();
    let given = recorder.given;
    let whole = Cell::new(0);
    after_a_lost_power(before, &given, |mut left| {
        if is_wiped(&left.bytes(0, WIPED_PROBE)) {
            lay_template(&mut left, 1 << 40, &mut template().as_slice(), [7; 16]).unwrap();
        } else {
            whole.set(whole.get() + 1);
        }
        assert!(left.blocks == disk.blocks, "neither wiped nor whole");
    });
    assert!(whole.get() > 0);
}
