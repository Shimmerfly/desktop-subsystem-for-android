//! What a disk file does not use given back, on VHDX files with an ext4 inside, both made
//! here.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::test_image::*;
use super::*;
use crate::vhdx::test_image::{seal, set_item, vhdx_like_qemu_img, BAT_AT, METADATA_AT};

const KIB: usize = 1 << 10;

/// A disk file in memory, whose holes are kept apart from its bytes.
struct Memory {
    bytes: Vec<u8>,
    /// The units that are holes.
    holes: BTreeSet<u64>,
    released: Vec<(u64, u64)>,
    /// How much was read, and in how many reads.
    read: usize,
    reads: usize,
    /// After this many releases, or reads, set the flag.
    stop_after: Option<(usize, Arc<AtomicBool>)>,
    stop_after_reads: Option<(usize, Arc<AtomicBool>)>,
    /// After this many releases, fail.
    fail_after: Option<usize>,
    /// How many pieces it is in after so many releases.
    in_pieces: fn(usize) -> u64,
}

fn memory(bytes: Vec<u8>) -> Memory {
    Memory {
        bytes,
        holes: BTreeSet::new(),
        released: Vec::new(),
        read: 0,
        reads: 0,
        stop_after: None,
        stop_after_reads: None,
        fail_after: None,
        in_pieces: |_| 1,
    }
}

fn file_of(disk: &[u8]) -> Memory {
    memory(super::test_image::vhdx(disk))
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
        self.read += buf.len();
        self.reads += 1;
        if let Some((n, stop)) = &self.stop_after_reads {
            if self.reads >= *n {
                stop.store(true, Ordering::Release);
            }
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

    fn pieces(&mut self) -> io::Result<u64> {
        Ok((self.in_pieces)(self.released.len()))
    }

    fn release(&mut self, range: &FreeRange) -> io::Result<()> {
        if self.fail_after.is_some_and(|n| self.released.len() >= n) {
            return Err(io::Error::other("the volume went away"));
        }
        assert!(range.at() % UNIT == 0 && range.len() % UNIT == 0);
        self.bytes[range.at() as usize..range.end() as usize].fill(0);
        self.holes.extend(range.at() / UNIT..range.end() / UNIT);
        self.released.push((range.at(), range.len()));
        if let Some((n, stop)) = &self.stop_after {
            if self.released.len() >= *n {
                stop.store(true, Ordering::Release);
            }
        }
        Ok(())
    }
}

fn go(file: &mut Memory) -> Result<Run, String> {
    release(file, &AtomicBool::new(false), &mut || Ok(()))
}

fn find(file: &mut Memory) -> FreeSpace {
    FreeSpace::find(file, &AtomicBool::new(false))
        .unwrap()
        .unwrap()
}

/// Where in `file` the byte at `at` of its disk is.
fn in_the_file(file: &[u8], at: usize) -> Option<usize> {
    let layout = crate::vhdx::layout(&mut io::Cursor::new(file)).unwrap();
    let size = layout.block_size as usize;
    layout.blocks[at / size].map(|block| block as usize + at % size)
}

/// The units of `file` that may be given back, by what the test made.
fn free_in_the_file(file: &[u8]) -> BTreeSet<u64> {
    free_units()
        .into_iter()
        .filter_map(|at| in_the_file(file, at))
        .map(|at| at as u64 / UNIT)
        .collect()
}

/// Checks `file` reads as `before` but for `free` units, which may read as zeros.
fn check_in_use(file: &Memory, before: &[u8], free: &BTreeSet<u64>) {
    assert_eq!(file.bytes.len(), before.len());
    let unit = UNIT as usize;
    for (i, (now, was)) in file.bytes.chunks(unit).zip(before.chunks(unit)).enumerate() {
        let released = free.contains(&(i as u64)) && now.iter().all(|&b| b == 0);
        assert!(released || now == was, "unit {i} of the file changed");
    }
}

#[test]
fn nfr9_what_is_deleted_is_released_and_every_byte_in_use_stays() {
    let mut file = file_of(&disk());
    let before = file.bytes.clone();
    let free = free_in_the_file(&before);
    assert!(free.len() > 200);
    // What is free holds something: nothing is told by its zeros.
    for unit in &free {
        let bytes = &before[(unit * UNIT) as usize..][..UNIT as usize];
        assert!(bytes.iter().all(|&b| b != 0));
    }
    let found = find(&mut file);
    let in_use = in_use_digest(&mut file, &found).unwrap();
    let contents = contents_digest(&mut file, &found).unwrap();
    let run = go(&mut file).unwrap();
    let all = Run {
        free_bytes: free_bytes(),
        held_bytes: free_bytes(),
        finished: true,
        in_pieces: false,
        pieces: (1, 1),
    };
    assert_eq!(run, all);
    check_in_use(&file, &before, &free);
    assert_eq!(file.holes, free);
    // What is free is the same after, and so are the digests of what is in use.
    assert_eq!(find(&mut file), found);
    assert_eq!(in_use_digest(&mut file, &found).unwrap(), in_use);
    assert_eq!(contents_digest(&mut file, &found).unwrap(), contents);
    // A second run finds nothing held.
    file.released.clear();
    assert_eq!(go(&mut file).unwrap().held_bytes, 0);
    assert!(file.released.is_empty());
}

#[test]
fn nfr9_the_digests_are_of_every_byte_in_use_and_of_no_other() {
    let good = disk();
    let digests = |disk: &[u8]| {
        let mut file = file_of(disk);
        let free = find(&mut file);
        let in_use = in_use_digest(&mut file, &free).unwrap();
        (in_use, contents_digest(&mut file, &free).unwrap())
    };
    let before = digests(&good);
    // One byte of a file, of one not written yet, of what is before the partition, and of an
    // inode nothing reads.
    for at in [
        block_at(3, FILE + 7) + 99,
        block_at(UNWRITTEN_GROUP, FILE),
        DATA_AT - 1,
        inode_at(3) + 300,
    ] {
        let mut disk = good.clone();
        disk[at] ^= 1;
        let after = digests(&disk);
        assert!(after.0 != before.0 && after.1 != before.1, "{at}");
    }
    let mut disk = good.clone();
    disk[free_units()[5]] ^= 1;
    assert_eq!(digests(&disk), before);
    // That of the contents, wherever the file has its blocks.
    let mut other = memory(vhdx_like_qemu_img(&good, 2 * MIB));
    let free = find(&mut other);
    assert_eq!(contents_digest(&mut other, &free).unwrap(), before.1);
    assert_ne!(in_use_digest(&mut other, &free).unwrap(), before.0);
}

#[test]
fn nfr9_a_measurement_says_the_same_and_changes_nothing() {
    let mut file = file_of(&disk());
    let measured = measure(&mut file, &AtomicBool::new(false)).unwrap();
    assert!(file.released.is_empty());
    assert_eq!(measured, go(&mut file).unwrap());
}

#[test]
fn nfr9_what_is_free_is_found_without_reading_it() {
    let mut file = file_of(&disk());
    go(&mut file).unwrap();
    // The VHDX's own tables are most of it.
    assert!(file.read < 8 * MIB, "{} bytes", file.read);
}

fn bat(file: &mut [u8], block: usize, entry: u64) {
    file[BAT_AT + block * 8..][..8].copy_from_slice(&entry.to_le_bytes());
}

fn bat_entry(file: &[u8], block: usize) -> u64 {
    u64::from_le_bytes(file[BAT_AT + block * 8..][..8].try_into().unwrap())
}

#[test]
fn nfr9_what_nothing_in_the_file_names_is_left_to_hyper_v() {
    let mut file = file_of(&disk());
    let end = file.bytes.len();
    file.bytes.resize(end + 3 * MIB + 5, 0xEE);
    let before = file.bytes.clone();
    let free = free_in_the_file(&before);
    go(&mut file).unwrap();
    check_in_use(&file, &before, &free);
    assert_eq!(file.holes, free);
    // A block past the file system, which its entry gave up.
    for (state, named) in [(3, false), (3, true), (0, false), (2, true)] {
        let mut disk = disk();
        disk.resize(44 * MIB, 0);
        disk[41 * MIB] = 1;
        let mut file = file_of(&disk);
        let entry = bat_entry(&file.bytes, 10);
        assert_eq!(entry & 7, 6);
        let at = entry >> 20 << 20;
        bat(&mut file.bytes, 10, if named { at | state } else { state });
        go(&mut file).unwrap();
        assert_eq!(file.holes.range(at / UNIT..).count(), 0, "{state}");
    }
}

#[test]
fn nfr9_a_file_in_too_many_pieces_gets_no_more_holes() {
    // At the limit already, and nearly: each hole may add two.
    type InPieces = fn(usize) -> u64;
    let cases: [(InPieces, usize); 2] = [
        (|_| MOST_PIECES, 0),
        (|n| MOST_PIECES - 6 + 2 * n as u64, 3),
    ];
    for (in_pieces, released) in cases {
        let mut file = file_of(&disk());
        let before = file.bytes.clone();
        file.in_pieces = in_pieces;
        let run = go(&mut file).unwrap();
        assert!(run.in_pieces && !run.finished);
        assert_eq!(file.released.len(), released);
        assert_eq!(run.pieces, (in_pieces(0), in_pieces(released)));
        check_in_use(&file, &before, &free_in_the_file(&before));
        // The longest ones were first.
        let rest = measure(&mut file, &AtomicBool::new(false)).unwrap();
        assert_eq!(rest.held_bytes + run.held_bytes, free_bytes());
        assert!(file.released.iter().all(|(_, len)| *len >= 1 << 20));
    }
    // Where the holes make fewer pieces than they might, it goes on.
    let mut file = file_of(&disk());
    file.in_pieces = |n| if n == 0 { MOST_PIECES - 6 } else { 7 };
    let run = go(&mut file).unwrap();
    assert!(run.finished && !run.in_pieces);
    assert_eq!(run.pieces, (MOST_PIECES - 6, 7));
}

#[test]
fn nfr9_a_file_released_into_is_known_by_the_blocks_it_holds_nothing_of() {
    // 20 blocks, all there.
    let mut disk = disk();
    disk.resize(80 * MIB, 0);
    for block in disk.chunks_mut(VHDX_BLOCK) {
        block[VHDX_BLOCK - 1] = 1;
    }
    let mut file = file_of(&disk);
    let units = VHDX_BLOCK as u64 / UNIT;
    let block = |file: &Memory, n: usize| in_the_file(&file.bytes, n * VHDX_BLOCK).unwrap() as u64;
    assert!(!looks_released(&mut file).unwrap());
    // One never released into: every block has holes, where nothing was ever written, and a
    // tenth of them are almost only that.
    for n in 0..20 {
        let first = block(&file, n) / UNIT;
        let kept = if n < 2 { 1 } else { 2 };
        file.holes.extend(first..first + units - kept);
    }
    assert!(!looks_released(&mut file).unwrap());
    // One released into: there are more.
    let third = block(&file, 2) / UNIT;
    file.holes.extend(third..third + units);
    assert!(looks_released(&mut file).unwrap());
    // Of one that cannot be read nothing is said.
    file.bytes[0] = 0;
    assert!(looks_released(&mut file).is_err());
}

#[test]
fn nfr9_no_hole_is_made_in_a_file_not_known_as_one_with_holes() {
    let mut file = file_of(&disk());
    let never = AtomicBool::new(false);
    let why = release(&mut file, &never, &mut || Err("the volume is full".into())).unwrap_err();
    assert!(why.contains("full"));
    assert!(file.released.is_empty());
    let mut begun = 0;
    let mut begin = || {
        begun += 1;
        Ok(())
    };
    release(&mut file, &never, &mut begin).unwrap();
    // Nor is it said of one nothing is released of.
    release(&mut file, &never, &mut begin).unwrap();
    put16(&mut file.bytes, 0, 0);
    release(&mut file, &never, &mut begin).unwrap_err();
    assert_eq!(begun, 1);
}

#[test]
fn nfr9_what_data_holds_is_handed_over_as_the_guest_sees_it() {
    let good = disk();
    let mut file = file_of(&good);
    let before = file.bytes.clone();
    let export = |file: &mut Memory| {
        let mut out = vec![0u8; 36 * MIB];
        let len = export_data(file, &mut |at, bytes| {
            out[at as usize..at as usize + bytes.len()].copy_from_slice(bytes);
            Ok(())
        });
        (len, out)
    };
    let (len, out) = export(&mut file);
    assert_eq!(len.unwrap(), 36 * MIB as u64);
    assert!(out == good[DATA_AT..DATA_AT + 36 * MIB]);
    assert!(file.bytes == before && file.released.is_empty());
    // Holes are not read, nor is what is free asked for: a file system that is not clean too.
    let mut unclean = good.clone();
    put16(&mut unclean, SB + 0x3A, 0);
    assert!(export(&mut file_of(&unclean)).1 == unclean[DATA_AT..DATA_AT + 36 * MIB]);
    let released = go(&mut file).unwrap().held_bytes as usize;
    file.read = 0;
    let (len, out) = export(&mut file);
    len.unwrap();
    assert!(file.read + released < before.len() + 8 * MIB);
    let free: BTreeSet<usize> = free_units().into_iter().collect();
    for at in (DATA_AT..DATA_AT + 36 * MIB).step_by(UNIT as usize) {
        let unit = &out[at - DATA_AT..][..UNIT as usize];
        if free.contains(&at) {
            assert!(unit.iter().all(|&b| b == 0));
        } else {
            assert!(unit == &good[at..at + UNIT as usize]);
        }
    }
    let full = export_data(&mut file, &mut |_, _| Err(io::Error::other("full")));
    assert!(full.unwrap_err().contains("full"));
}

#[test]
fn nfr9_a_partition_table_that_is_not_as_expected_is_left_alone() {
    /// Where the second entry and the copy's header are.
    const SECOND: usize = 1024 + 128;
    const COPY: usize = 40 * MIB - 512;
    fn second(d: &mut [u8], name: &str, id: u8, first: usize, last: usize) {
        d[SECOND..SECOND + 16].fill(0xAF);
        d[SECOND + 16..SECOND + 32].fill(id);
        for (i, unit) in name.encode_utf16().enumerate() {
            put16(d, SECOND + 56 + 2 * i, unit);
        }
        put32(d, SECOND + 32, first as u32);
        put32(d, SECOND + 40, last as u32);
        seal_partitions(d);
    }
    const FREE: usize = 39 * MIB / 512;
    check_left_alone(&[
        ("checksum does not hold", |d| d[512 + 60] ^= 1),
        ("checksum does not hold", |d| d[1024 + 40] ^= 1),
        ("checksum does not hold", |d| d[COPY + 60] ^= 1),
        ("checksum does not hold", |d| d[COPY - 512 + 40] ^= 1),
        ("no GUID partition table", |d| d[COPY] = 0),
        ("no GUID partition table", |d| d[512 + 12] = 91),
        ("not laid out", |d| {
            d[512 + 41] = 0xFF;
            d[512 + 45] = 0xFF;
            seal_partitions(d);
        }),
        ("overlap", |d| {
            second(d, "misc", 1, 20 * MIB / 512, 21 * MIB / 512)
        }),
        ("one name", |d| second(d, "userdata", 1, FREE, FREE)),
        ("one name", |d| second(d, "misc", 0, FREE, FREE)),
        ("outside the disk", |d| {
            second(d, "misc", 1, FREE, 41 * MIB / 512);
        }),
        ("outside the disk", |d| second(d, "misc", 1, 1, 1)),
        ("differ", |d| {
            // A copy with checksums of its own, of other entries.
            let mut other = d.to_vec();
            second(&mut other, "misc", 1, FREE, FREE);
            d[COPY - 512..].copy_from_slice(&other[COPY - 512..]);
        }),
    ]);
    // One that has another partition is as good.
    let mut good = disk();
    second(&mut good, "misc", 1, FREE, FREE);
    assert!(go(&mut file_of(&good)).unwrap().finished);
}

#[test]
fn nfr9_a_file_system_made_to_be_walked_again_and_again_is_refused_before_that() {
    // Every group's inodes the same table's: group 0's, read once for each otherwise.
    let mut crafted = disk();
    for g in 1..GROUPS {
        put32(&mut crafted, desc_at(g) + 8, TABLE as u32);
    }
    checksum_descriptors(&mut crafted);
    let mut file = file_of(&crafted);
    let why = go(&mut file).unwrap_err();
    assert!(why.contains("two owners"), "{why}");
    let inodes = file.reads;
    // A tree block that is its own child, and one all of whose children are one block.
    let index = |to: usize| {
        let mut index = [0; 12];
        put32(&mut index, 4, to as u32);
        index
    };
    for (child, depth) in [(TREE, 5), (FILE, 5)] {
        let mut crafted = disk();
        inode(&mut crafted, 11, 0x81A4, 5, index(TREE));
        let tree = block_at(0, TREE);
        put16(&mut crafted, tree + 2, 340);
        put16(&mut crafted, tree + 6, depth - 1);
        for i in 0..340 {
            crafted[tree + 12 + i * 12..][..12].copy_from_slice(&index(child));
        }
        let mut file = file_of(&crafted);
        assert!(go(&mut file).is_err());
        assert!(file.reads < inodes + 20, "{} reads", file.reads);
    }
    // Extents of one file over the same blocks.
    let mut crafted = disk();
    let tree = block_at(0, TREE);
    put16(&mut crafted, tree + 2, 340);
    for i in 0..340 {
        crafted[tree + 12 + i * 12..][..12].copy_from_slice(&extent(FILE, FILE_BLOCKS));
    }
    let why = go(&mut file_of(&crafted)).unwrap_err();
    assert!(why.contains("two owners"), "{why}");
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
        let error = go(&mut file).unwrap_err();
        assert!(error.contains(why), "{i}: {error}, not {why}");
        assert!(file.released.is_empty());
    }
    // A file that is no VHDX at all.
    assert!(go(&mut memory(vec![0; 4 * MIB])).is_err());
    assert!(go(&mut memory(Vec::new())).is_err());
}

/// Adds `by` to the number of two bytes at `at` of group `g`'s descriptor.
fn desc16(d: &mut [u8], g: usize, at: usize, by: i32) {
    let at = desc_at(g) + at;
    let was = u16::from_le_bytes([d[at], d[at + 1]]);
    put16(d, at, (i32::from(was) + by) as u16);
    checksum_descriptors(d);
}

/// Adds `by` to the number at `at` of the superblock.
fn sb32(d: &mut [u8], at: usize, by: i32) {
    let was = u32::from_le_bytes(d[SB + at..SB + at + 4].try_into().unwrap());
    put32(d, SB + at, (was as i32 + by) as u32);
}

/// Flips the bit of a block in group `g`'s block bitmap, and changes the counts with it.
fn flip(d: &mut [u8], g: usize, block: usize) {
    let at = block_at(g, BLOCK_BITMAP) + block / 8;
    let bit = 1 << (block % 8);
    d[at] ^= bit;
    let by = if d[at] & bit != 0 { -1 } else { 1 };
    desc16(d, g, 0x0C, by);
    sb32(d, 0x0C, by);
}

type Change = fn(&mut [u8]);

/// Checks that a disk with each of `changes` made is left alone, for what it says.
fn check_left_alone(changes: &[(&str, Change)]) {
    let good = disk();
    for (i, (why, change)) in changes.iter().enumerate() {
        let mut disk = good.clone();
        change(&mut disk);
        let mut file = file_of(&disk);
        let before = file.bytes.clone();
        let error = go(&mut file).unwrap_err();
        assert!(error.contains(why), "{i}: {error}, not {why}");
        assert!(file.released.is_empty() && file.bytes == before);
    }
}

#[test]
fn nfr9_a_file_system_not_unmounted_cleanly_is_left_alone() {
    check_left_alone(&[
        ("not unmounted cleanly", |d| put16(d, SB + 0x3A, 0)),
        ("not unmounted cleanly", |d| put16(d, SB + 0x3A, 3)),
        ("not unmounted cleanly", |d| put32(d, SB + 0x60, 0x0046)),
        ("files to remove", |d| put32(d, SB + 0xE8, 12)),
        ("journal is not empty", |d| {
            d[block_at(0, JOURNAL) + 0x1F] = 1;
        }),
        ("journal has no superblock", |d| {
            d[block_at(0, JOURNAL)] ^= 1;
        }),
        ("journal is not where", |d| put32(d, SB + 0xE0, 9)),
        ("journal's extent tree", |d| d[inode_at(8) + 0x28] ^= 1),
        ("journal is not in extents", |d| {
            put32(d, inode_at(8) + 0x20, 0);
        }),
        ("other than ext4", |d| d[DATA_AT + 512] = 1),
    ]);
}

#[test]
fn nfr9_a_file_system_this_does_not_know_is_left_alone() {
    check_left_alone(&[
        ("no userdata", |d| {
            d[1024 + 56] = b'x';
            seal_partitions(d);
        }),
        ("no ext4", |d| put16(d, SB + 0x38, 0)),
        ("carry no checksum", |d| put32(d, SB + 0x64, 1)),
        ("bigalloc", |d| put32(d, SB + 0x64, 0x0211)),
        ("superblock's checksum", |d| put32(d, SB + 0x64, 0x0401)),
        ("unknown compatible", |d| put32(d, SB + 0x5C, 0x1004)),
        ("unknown incompatible", |d| put32(d, SB + 0x60, 0x8042)),
        ("unknown read-only", |d| put32(d, SB + 0x64, 0x4011)),
        ("laid out", |d| put16(d, SB + 0xCE, 1)),
        ("laid out", |d| sb32(d, 0, 1)),
        ("do not fit", |d| put32(d, SB + 0x04, 100_000)),
        ("geometry", |d| put32(d, SB + 0x28, 1 << 20)),
    ]);
}

#[test]
fn nfr9_a_file_system_whose_descriptors_or_counts_differ_is_left_alone() {
    check_left_alone(&[
        ("carries checksum", |d| d[desc_at(5) + 0x0C] ^= 1),
        ("outside the file system", |d| {
            put32(d, desc_at(7) + 8, BLOCKS as u32 - 1);
            checksum_descriptors(d);
        }),
        ("outside the file system", |d| {
            put32(d, desc_at(4), BLOCKS as u32);
            checksum_descriptors(d);
        }),
        ("two owners", |d| {
            put32(d, desc_at(4), (3 * GROUP_BLOCKS + FILE) as u32);
            checksum_descriptors(d);
        }),
        ("more unused inodes", |d| desc16(d, 4, 0x1C, 1)),
        ("a table never made", |d| desc16(d, 4, 0x1C, -1)),
        ("the superblock says", |d| sb32(d, 0x0C, 1)),
        ("the superblock says", |d| sb32(d, 0x10, -1)),
        ("its descriptor says", |d| {
            desc16(d, 3, 0x0C, 1);
            desc16(d, 5, 0x0C, -1);
        }),
        // The group whose bitmap was never made.
        ("its descriptor says", |d| {
            desc16(d, EMPTY_GROUP, 0x0C, 1);
            sb32(d, 0x0C, 1);
        }),
        ("was never made", |d| {
            let start = EMPTY_GROUP * GROUP_BLOCKS + FILE;
            inode(d, 17, 0x81A4, 0, extent(start, 1));
        }),
    ]);
}

#[test]
fn nfr9_a_bitmap_that_differs_by_one_block_from_the_inodes_is_left_alone() {
    const FREE: &str = "is marked free and is in use";
    check_left_alone(&[
        // Free where a file is, one not written yet, an extent tree, the attributes of a file,
        // the journal, and what is the groups' own: descriptors, a superblock's copy, a
        // bitmap, a table's unused end.
        (FREE, |d| flip(d, 3, FILE)),
        (FREE, |d| flip(d, UNWRITTEN_GROUP, FILE + FILE_BLOCKS - 1)),
        (FREE, |d| flip(d, 0, TREE)),
        (FREE, |d| flip(d, 0, ATTRIBUTES)),
        (FREE, |d| flip(d, 0, JOURNAL + 9)),
        (FREE, |d| flip(d, 0, 1)),
        (FREE, |d| flip(d, 5, 0)),
        (FREE, |d| flip(d, 4, BLOCK_BITMAP)),
        (FREE, |d| flip(d, 4, TABLE + 255)),
        // Past the last group's end.
        (FREE, |d| {
            d[block_at(7, BLOCK_BITMAP) + (GROUP_BLOCKS - 128) / 8] &= !1;
        }),
        ("is marked in use and is nobody's", |d| flip(d, 3, 300)),
        ("is marked in use and is nobody's", |d| {
            let start = 3 * GROUP_BLOCKS + FILE;
            inode(d, 14, 0x81A4, 0, extent(start, FILE_BLOCKS - 1));
        }),
        // A file past those ever used that nothing counts, whose blocks are in use.
        ("is marked in use and is nobody's", |d| {
            flip(d, 3, 301);
            inode(d, 100, 0x81A4, 0, extent(3 * GROUP_BLOCKS + 301, 1));
        }),
    ]);
}

#[test]
fn nfr9_an_inode_that_is_not_as_expected_is_left_alone() {
    check_left_alone(&[
        ("inode bitmap differs from its count", |d| {
            d[block_at(0, INODE_BITMAP) + 2] &= !8;
        }),
        ("an inode past those", |d| {
            // Inode 20 free, and one past those ever used in use.
            d[block_at(0, INODE_BITMAP) + 2] &= !8;
            d[block_at(0, INODE_BITMAP) + 5] |= 1;
        }),
        ("is in use and marked free", |d| {
            put16(d, inode_at(22) + 0x1A, 1);
        }),
        ("is marked in use and is not", |d| {
            put16(d, inode_at(14) + 0x1A, 0);
        }),
        ("extent tree is not valid", |d| d[inode_at(14) + 0x28] ^= 1),
        ("extent tree is not valid", |d| {
            put16(d, inode_at(14) + 0x2A, 5);
        }),
        ("extent tree is not valid", |d| {
            put16(d, inode_at(14) + 0x2E, 6);
        }),
        // A branch where a leaf should be, and one in two trees.
        ("extent tree is not valid", |d| {
            put16(d, block_at(0, TREE) + 6, 1);
        }),
        ("two owners", |d| {
            let mut index = [0; 12];
            put32(&mut index, 4, TREE as u32);
            inode(d, 14, 0x81A4, 1, index);
        }),
        ("outside the file system", |d| {
            inode(d, 14, 0x81A4, 0, extent(BLOCKS - 1, 2));
        }),
        ("outside the file system", |d| {
            inode(d, 14, 0x81A4, 0, extent(0, 1));
        }),
        ("two owners", |d| {
            let start = 4 * GROUP_BLOCKS + FILE;
            inode(d, 14, 0x81A4, 0, extent(start, FILE_BLOCKS));
        }),
        ("not in extents", |d| put32(d, inode_at(14) + 0x20, 0)),
        ("not in extents", |d| put32(d, inode_at(19) + 0x1C, 16)),
        ("are not known", |d| {
            put32(d, inode_at(14) + 0x20, 0x1008_0000);
        }),
    ]);
}

/// On a disk that grew, the descriptors are in the groups they describe: here one block of
/// them, in group 0, copied into group 1 alone.
#[test]
fn nfr9_the_descriptors_of_a_grown_disk_are_never_free() {
    let mut disk = disk();
    put32(&mut disk, SB + 0x60, 0x0052);
    // The others that have a copy of the superblock have no descriptors after it now.
    for g in [3, 5, 7] {
        flip(&mut disk, g, 1);
    }
    let mut file = file_of(&disk);
    let before = file.bytes.clone();
    assert!(go(&mut file).unwrap().finished);
    check_in_use(&file, &before, &free_in_the_file(&before));
    flip(&mut disk, 1, 1);
    let error = go(&mut file_of(&disk)).unwrap_err();
    assert!(error.contains("is marked free and is in use"), "{error}");
}

#[test]
fn nfr9_a_table_in_use_to_the_middle_of_a_unit_keeps_that_unit() {
    // 200 inodes of group 0 were in use, 100 KiB: its first two units hold inodes.
    let mut disk = disk();
    put16(&mut disk, desc_at(0) + 0x1C, (INODES - 200) as u16);
    disk[inode_at(EVER_USED + 1)..inode_at(200) + 512].fill(0);
    checksum_descriptors(&mut disk);
    let mut file = file_of(&disk);
    let table = in_the_file(&file.bytes, block_at(0, TABLE)).unwrap() as u64 / UNIT;
    go(&mut file).unwrap();
    assert!(!file.holes.contains(&table) && !file.holes.contains(&(table + 1)));
    assert!(file.holes.contains(&(table + 2)));
}

#[test]
fn nfr9_a_run_stopped_for_android_ends_at_once_and_the_next_goes_on() {
    let mut file = file_of(&disk());
    let before = file.bytes.clone();
    let free = free_in_the_file(&before);
    let stop = Arc::new(AtomicBool::new(false));
    file.stop_after = Some((3, Arc::clone(&stop)));
    let run = release(&mut file, &stop, &mut || Ok(())).unwrap();
    assert!(!run.finished);
    assert_eq!(file.released.len(), 3);
    check_in_use(&file, &before, &free);
    // One told to stop before it starts changes nothing.
    let again = release(&mut file, &stop, &mut || Ok(())).unwrap();
    assert!(!again.finished && again.held_bytes == 0);
    file.stop_after = None;
    let rest = go(&mut file).unwrap();
    assert!(rest.finished);
    assert_eq!(run.held_bytes + rest.held_bytes, free_bytes());
    assert_eq!(file.holes, free);
    check_in_use(&file, &before, &free);
}

#[test]
fn nfr9_a_run_stopped_while_it_finds_what_is_free_releases_nothing() {
    let mut file = file_of(&disk());
    find(&mut file);
    let reads = file.reads;
    for n in 1..=reads {
        let mut file = file_of(&disk());
        let stop = Arc::new(AtomicBool::new(false));
        file.stop_after_reads = Some((n, Arc::clone(&stop)));
        let run = release(&mut file, &stop, &mut || Ok(())).unwrap();
        assert!(!run.finished && file.released.is_empty(), "{n} of {reads}");
    }
}

#[test]
fn nfr9_a_run_that_fails_leaves_what_is_in_use_and_the_next_goes_on() {
    let mut file = file_of(&disk());
    let before = file.bytes.clone();
    let free = free_in_the_file(&before);
    file.fail_after = Some(2);
    assert!(go(&mut file).unwrap_err().contains("went away"));
    check_in_use(&file, &before, &free);
    file.fail_after = None;
    assert!(go(&mut file).unwrap().finished);
    assert_eq!(file.holes, free);
    check_in_use(&file, &before, &free);
}
