//! The zeros of the unused inode tables given back, on VHDX files with an ext4 inside, both
//! made here.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::test_image::*;
use super::*;
use crate::vhdx::test_image::{seal, set_item, vhdx_like_qemu_img, BAT_AT, METADATA_AT};

/// A disk file in memory, whose holes are kept apart from its bytes.
struct Memory {
    bytes: Vec<u8>,
    /// The units that are holes.
    holes: BTreeSet<u64>,
    released: Vec<(u64, u64)>,
    /// How many holes were read among whole units of the payload blocks.
    hole_reads: usize,
    /// How many whole units of the payload blocks were read.
    read_units: u64,
    /// After this many releases, set the flag.
    stop_after: Option<(usize, Arc<AtomicBool>)>,
    /// After this many releases, fail.
    fail_after: Option<usize>,
}

fn memory(bytes: Vec<u8>) -> Memory {
    Memory {
        bytes,
        holes: BTreeSet::new(),
        released: Vec::new(),
        hole_reads: 0,
        read_units: 0,
        stop_after: None,
        fail_after: None,
    }
}

impl DiskFile for Memory {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        let end = at as usize + buf.len();
        if end > self.bytes.len() {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        if buf.len() as u64 >= UNIT && at >= 4 * MIB as u64 {
            self.read_units += buf.len() as u64 / UNIT;
            self.hole_reads += self.holes.range(at / UNIT..end as u64 / UNIT).count();
        }
        buf.copy_from_slice(&self.bytes[at as usize..end]);
        Ok(())
    }

    fn allocated(&mut self, at: u64, len: u64) -> io::Result<Vec<(u64, u64)>> {
        Ok((at / UNIT..(at + len).div_ceil(UNIT))
            .filter(|unit| !self.holes.contains(unit))
            .map(|unit| (unit * UNIT, UNIT))
            .collect())
    }

    fn release(&mut self, range: &ZeroRange) -> io::Result<()> {
        if self.fail_after.is_some_and(|n| self.released.len() >= n) {
            return Err(io::Error::other("the volume went away"));
        }
        assert!(range.at() % UNIT == 0 && range.len() % UNIT == 0);
        // The file's own bytes: a hole reads as zeros, so nothing else may become one.
        let bytes = &self.bytes[range.at() as usize..range.end() as usize];
        assert!(bytes.iter().all(|&b| b == 0), "a byte that is not zero");
        for unit in range.at() / UNIT..range.end() / UNIT {
            assert!(self.holes.insert(unit), "released twice");
        }
        self.released.push((range.at(), range.len()));
        if let Some((n, stop)) = &self.stop_after {
            if self.released.len() >= *n {
                stop.store(true, Ordering::Release);
            }
        }
        Ok(())
    }
}

fn go(file: &mut Memory, known: Option<u64>) -> Result<Run, String> {
    release(file, known, &AtomicBool::new(false))
}

/// Where the byte at `at` in `file` is on the virtual disk.
fn on_the_disk(file: &Memory, at: u64) -> u64 {
    let layout = crate::vhdx::layout(&mut io::Cursor::new(&file.bytes)).unwrap();
    let (block, start) = layout
        .blocks
        .iter()
        .enumerate()
        .find_map(|(i, b)| {
            b.map(|b| (i as u64, b))
                .filter(|(_, b)| at >= *b && at < b + layout.block_size)
        })
        .expect("a release outside every block");
    block * layout.block_size + (at - start)
}

#[test]
fn nfr9_only_the_zeros_of_the_unused_inode_tables_are_released() {
    let mut file = memory(super::test_image::vhdx(&disk()));
    let before = contents_digest(&mut file).unwrap();
    let run = go(&mut file, None).unwrap();
    assert_eq!(run.end, End::Finished);
    assert_eq!(
        (run.unused_bytes, run.held_bytes, run.zero_bytes),
        (UNUSED, UNUSED, UNUSED)
    );
    assert_eq!(run.written_bytes, 0);
    assert_eq!(run.left(), Some(0));
    for &(at, len) in &file.released {
        let first = on_the_disk(&file, at) as usize;
        let last = on_the_disk(&file, at + len - 1) as usize;
        assert!(
            (0..GROUPS).any(|g| first >= table_at(g) && last < table_at(g) + TABLE),
            "{first}..={last} is not in one table"
        );
    }
    assert_eq!(contents_digest(&mut file).unwrap(), before);
}

#[test]
fn nfr9_one_byte_that_is_not_zero_keeps_its_unit() {
    let mut disk = disk();
    // The last byte of the fifth unit of group 3's table, and the first of group 5's.
    disk[table_at(3) + 5 * UNIT as usize - 1] = 1;
    disk[table_at(5)] = 0x80;
    let mut file = memory(super::test_image::vhdx(&disk));
    let run = go(&mut file, None).unwrap();
    assert_eq!(run.written_bytes, 2 * UNIT);
    assert_eq!(run.zero_bytes, UNUSED - 2 * UNIT);
    assert_eq!(run.left(), Some(2 * UNIT));
}

#[test]
fn nfr9_a_table_in_use_to_the_middle_of_a_unit_keeps_that_unit() {
    let mut disk = disk();
    // 200 inodes of group 2, 100 KiB: its first two units hold inodes.
    let at = desc_at(2);
    put16(&mut disk, at + 0x12, 0);
    put16(&mut disk, at + 0x1C, INODES - 200);
    checksum_descriptors(&mut disk);
    let mut file = memory(super::test_image::vhdx(&disk));
    assert_eq!(go(&mut file, None).unwrap().unused_bytes, UNUSED - 2 * UNIT);
}

#[test]
fn nfr9_a_measurement_says_the_same_and_changes_nothing() {
    let mut file = memory(super::test_image::vhdx(&disk()));
    let measured = measure(&mut file, &AtomicBool::new(false)).unwrap();
    assert!(file.released.is_empty());
    assert_eq!(measured, go(&mut file, None).unwrap());
}

#[test]
fn nfr9_the_contents_digest_follows_what_the_disk_holds_not_the_file() {
    let mut disk = disk();
    let digest =
        |disk: &[u8], block| contents_digest(&mut memory(vhdx_like_qemu_img(disk, block))).unwrap();
    let before = digest(&disk, VHDX_BLOCK);
    assert_eq!(before, digest(&disk, 2 * MIB));
    disk[table_at(6) + 12345] = 1;
    assert_ne!(before, digest(&disk, VHDX_BLOCK));
}

#[test]
fn nfr9_the_file_digest_is_of_every_byte() {
    // Not a whole number of reads long, and no disk at all.
    let bytes: Vec<u8> = (0..CHUNK as usize + 12345).map(|i| i as u8).collect();
    let whole: [u8; 32] = Sha256::digest(&bytes).into();
    assert_eq!(file_digest(&mut memory(bytes)).unwrap(), whole);
    let mut file = memory(super::test_image::vhdx(&disk()));
    let before = file_digest(&mut file).unwrap();
    go(&mut file, None).unwrap();
    assert_eq!(file_digest(&mut file).unwrap(), before);
}

fn bat(file: &mut [u8], block: usize, entry: u64) {
    file[BAT_AT + block * 8..][..8].copy_from_slice(&entry.to_le_bytes());
}

fn bat_entry(file: &[u8], block: usize) -> u64 {
    u64::from_le_bytes(file[BAT_AT + block * 8..][..8].try_into().unwrap())
}

#[test]
fn nfr9_a_vhdx_that_is_not_as_expected_is_left_alone() {
    type Change = fn(&mut Vec<u8>);
    /// Where the file parameters' flags are.
    const FLAGS: usize = METADATA_AT + 64 * KIB + 4;
    let changes: [(&str, Change); 16] = [
        ("log to replay", |f| {
            f[128 * KIB + 48] = 1;
            seal(f);
        }),
        ("checksum does not hold", |f| f[64 * KIB + 100] ^= 1),
        ("version 2", |f| {
            f[64 * KIB + 66] = 2;
            seal(f);
        }),
        ("region tables do not hold", |f| f[192 * KIB + 100] ^= 1),
        ("region tables do not hold", |f| f[256 * KIB + 1000] = 1),
        ("a region this does not know", |f| {
            f[192 * KIB + 16] ^= 1;
            f[256 * KIB + 16] ^= 1;
            seal(f);
        }),
        ("a metadata item this does not know", |f| {
            set_item(f, 2, "11111111-2222-3333-4444-555555555555", 65536, 8);
        }),
        ("differencing disk", |f| f[FLAGS] = 2),
        ("fixed disk", |f| f[FLAGS] = 1),
        ("partly in a parent", |f| {
            let entry = bat_entry(f, 3) | 7;
            bat(f, 3, entry);
        }),
        ("is not a dynamic disk's", |f| {
            let entry = (bat_entry(f, 3) & !7) | 5;
            bat(f, 3, entry);
        }),
        ("outside the file", |f| bat(f, 3, (1 << 50) | 6)),
        ("outside the file", |f| {
            let cut = f.len() - MIB;
            f.truncate(cut);
        }),
        ("overlap", |f| {
            let entry = bat_entry(f, 0);
            bat(f, 3, entry);
        }),
        // On the metadata, and on the headers.
        ("overlap", |f| bat(f, 3, (3 << 20) | 6)),
        ("overlap", |f| bat(f, 3, 6)),
    ];
    let good = super::test_image::vhdx(&disk());
    for (i, (why, change)) in changes.into_iter().enumerate() {
        let mut bytes = good.clone();
        change(&mut bytes);
        let mut file = memory(bytes);
        let error = go(&mut file, None).unwrap_err();
        assert!(error.contains(why), "{i}: {error}, not {why}");
        assert!(file.released.is_empty());
    }
    // A file that is no VHDX at all.
    assert!(go(&mut memory(vec![0; 4 * MIB]), None).is_err());
    assert!(go(&mut memory(Vec::new()), None).is_err());
}

#[test]
fn nfr9_a_file_system_that_is_not_as_expected_is_left_alone() {
    type Change = fn(&mut [u8]);
    let changes: [(&str, Change); 13] = [
        ("not unmounted cleanly", |d| put16(d, SB + 0x3A, 0)),
        ("not unmounted cleanly", |d| put16(d, SB + 0x3A, 3)),
        ("not unmounted cleanly", |d| put32(d, SB + 0x60, 0x0004)),
        ("no ext4", |d| put16(d, SB + 0x38, 0)),
        ("carry no checksum", |d| put32(d, SB + 0x64, 0)),
        ("bigalloc", |d| put32(d, SB + 0x64, 0x0210)),
        ("superblock's checksum", |d| put32(d, SB + 0x64, 0x0400)),
        ("carries checksum", |d| d[desc_at(5) + 0x0C] ^= 1),
        ("do not fit", |d| put32(d, SB + 0x04, 100_000)),
        ("geometry", |d| put32(d, SB + 0x28, 1 << 20)),
        ("outside the file system", |d| {
            put32(d, desc_at(7) + 8, (GROUPS * GROUP / BLOCK) as u32 - 1);
            checksum_descriptors(d);
        }),
        ("more unused inodes", |d| {
            put16(d, desc_at(4) + 0x1C, INODES + 1);
            checksum_descriptors(d);
        }),
        ("no userdata", |d| d[1024 + 56] = b'x'),
    ];
    let good = disk();
    for (i, (why, change)) in changes.into_iter().enumerate() {
        let mut disk = good.clone();
        change(&mut disk);
        let mut file = memory(super::test_image::vhdx(&disk));
        let error = go(&mut file, None).unwrap_err();
        assert!(error.contains(why), "{i}: {error}, not {why}");
        assert!(file.released.is_empty());
    }
}

#[test]
fn nfr9_a_run_stopped_for_android_ends_at_once_and_the_next_goes_on() {
    let mut file = memory(super::test_image::vhdx(&disk()));
    let before = contents_digest(&mut file).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    file.stop_after = Some((3, Arc::clone(&stop)));
    let run = release(&mut file, None, &stop).unwrap();
    assert_eq!(run.end, End::Stopped);
    assert_eq!(run.left(), None);
    assert_eq!(file.released.len(), 3);
    assert_eq!(contents_digest(&mut file).unwrap(), before);
    // One told to stop before it starts changes nothing.
    assert_eq!(release(&mut file, None, &stop).unwrap().zero_bytes, 0);
    file.stop_after = None;
    file.hole_reads = 0;
    let rest = go(&mut file, run.left()).unwrap();
    assert_eq!(rest.end, End::Finished);
    assert_eq!(run.zero_bytes + rest.zero_bytes, UNUSED);
    assert_eq!(file.hole_reads, 0, "what is a hole already is not read");
    assert_eq!(contents_digest(&mut file).unwrap(), before);
}

#[test]
fn nfr9_a_run_that_fails_leaves_the_contents_and_the_next_goes_on() {
    let mut file = memory(super::test_image::vhdx(&disk()));
    let before = contents_digest(&mut file).unwrap();
    file.fail_after = Some(2);
    assert!(go(&mut file, None).unwrap_err().contains("went away"));
    assert_eq!(contents_digest(&mut file).unwrap(), before);
    file.fail_after = None;
    assert_eq!(go(&mut file, None).unwrap().end, End::Finished);
    assert_eq!(file.holes.len() as u64 * UNIT, UNUSED);
}

#[test]
fn nfr9_a_finished_disk_is_not_read_again_until_its_tables_hold_more() {
    let mut disk = disk();
    disk[table_at(3) + 100] = 1;
    let mut file = memory(super::test_image::vhdx(&disk));
    let known = go(&mut file, None).unwrap().left();
    assert_eq!(known, Some(UNIT));
    file.read_units = 0;
    let again = go(&mut file, known).unwrap();
    assert_eq!(again.end, End::NothingNew);
    assert_eq!(again.left(), known);
    assert_eq!(file.read_units, 0, "a finished disk's tables were read");
    // A hole that something, such as a compaction, filled with zeros.
    let first = *file.holes.first().unwrap();
    file.holes.remove(&first);
    let run = go(&mut file, known).unwrap();
    assert_eq!((run.end, run.zero_bytes), (End::Finished, UNIT));
}
