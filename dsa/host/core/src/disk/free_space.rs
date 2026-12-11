//! The space in the user's disk file that Android does not use, given back after it stops.
//!
//! A VHDX gives its host back only whole payload blocks, and the user's disk has blocks of
//! 16 MiB. What Android frees in smaller pieces stays in the file, as do the inode tables an
//! older DSA let ext4 write zeros over, and a compaction, which drops only blocks that are
//! zero throughout, gives back neither. [`release`] makes holes of them in the sparse disk
//! file, so that it holds what Android uses, to the [`UNIT`].
//!
//! What is free there holds whatever was last written to it. So nothing is decided by what it
//! holds, only by what says it is free:
//!
//! - In `/data`, [`dsa_ext4::free_space`]: ext4's bitmaps, which have to agree to the last
//!   block with what every inode in use says it owns. `/data` has to be unmounted cleanly.
//! - In the file, [`crate::vhdx::checked_layout`] says where that is. The VHDX has to be
//!   closed cleanly. What nothing in a VHDX names is Hyper-V's, and is left.
//!
//! Anything unexpected in either, or in the partition table between them
//! ([`super::gpt::checked_partitions`]), and the file is left as it is. A [`FreeRange`] is made by
//! that proof alone, and is all that [`DiskFile::release`] takes. The host keeps every other
//! program from opening the file from before the proof until after the release, so it holds
//! for what is released (see [`DiskFile`]).
//!
//! Every byte in use reads as before, after an interruption at any point too: what is released
//! is not in use, and neither the proof nor a release writes anything else. What is free may
//! become zeros, as it does when Hyper-V gives a block back.
//!
//! Nothing that is free is read. The proof reads the bitmaps, the inodes in use and their
//! extent trees, some tens of mebibytes, and [`super::space::after_stop`] says when it is
//! worth it.
//!
//! Each hole makes the file one of more pieces on its volume, and a file system keeps only so
//! many of one file: a release stops well before that ([`MOST_PIECES`]). A compaction would
//! write the holes full again, so a file that was released into is never compacted.

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};

use super::{gpt, DATA_PARTITION};
use crate::vhdx::{self, Layout, ReadAt, VirtualDisk};

pub use proved::{FreeRange, FreeSpace};

/// What is released is whole ones of these: the least NTFS makes a hole of in a sparse file.
pub const UNIT: u64 = 64 << 10;
/// The most pieces a file may be in on its volume for a release to make a hole in it. NTFS
/// keeps a file's pieces in records that are listed in at most 256 KiB, so in at most 8192 of
/// at least 1 KiB. Were each record but half full of the longest entry there is, 17 bytes,
/// that would be some 240,000 pieces. Past the limit NTFS refuses what makes another piece,
/// which for Android is a disk error as it writes into a hole.
pub const MOST_PIECES: u64 = 100_000;
/// A release goes on only while this many pieces more are left, so that a file near the limit
/// is not counted anew for every hole.
const PIECES_LEFT: u64 = 1024;
/// How much is read between two looks at whether to stop.
const CHUNK: u64 = 1 << 20;

/// The user's disk file, as a host opens it. A host that lets [`release`] change it holds it so
/// that nobody else can open it, from before the first read until it is dropped.
pub trait DiskFile {
    /// The file's length.
    fn len(&self) -> u64;
    /// Whether the file is empty.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Fills `buf` with the bytes at `at`. Reading past the end is an error.
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()>;
    /// Which parts of `len` bytes at `at` take space on the volume, `(offset, length)`.
    fn allocated(&mut self, at: u64, len: u64) -> io::Result<Vec<(u64, u64)>>;
    /// How many pieces the file is in on its volume, its holes among them.
    fn pieces(&mut self) -> io::Result<u64>;
    /// Makes a hole of `range`.
    fn release(&mut self, range: &FreeRange) -> io::Result<()>;
}

/// The one way to a [`FreeRange`].
mod proved {
    use super::{DiskFile, FileBytes, UNIT};
    use crate::vhdx::ReadAt;
    use std::io;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// The most one [`FreeRange`] is, so a release looks at whether to stop between them.
    const LARGEST: u64 = 16 << 20;

    /// A part of the disk file that Android does not use. Made by [`FreeSpace::find`] alone.
    #[derive(Debug, PartialEq, Eq)]
    pub struct FreeRange {
        at: u64,
        len: u64,
    }

    impl FreeRange {
        pub fn at(&self) -> u64 {
            self.at
        }
        pub fn len(&self) -> u64 {
            self.len
        }
        pub fn is_empty(&self) -> bool {
            self.len == 0
        }
        /// Where the range ends.
        pub fn end(&self) -> u64 {
            self.at + self.len
        }
    }

    /// What a disk file does not use.
    #[derive(Debug, PartialEq, Eq)]
    pub struct FreeSpace {
        ranges: Vec<FreeRange>,
        disk: Vec<(u64, u64)>,
    }

    impl FreeSpace {
        /// The parts of the file, whole [`UNIT`]s, in order.
        pub fn ranges(&self) -> &[FreeRange] {
            &self.ranges
        }

        /// The parts of the disk in the file that `/data` does not use, whole [`UNIT`]s, in
        /// order: the same wherever the file has them.
        pub fn on_the_disk(&self) -> &[(u64, u64)] {
            &self.disk
        }

        /// What `file` does not use, or `None` once `stop` is set. An error says why that
        /// cannot be proved, or what could not be read.
        pub fn find(
            file: &mut dyn DiskFile,
            stop: &AtomicBool,
        ) -> Result<Option<FreeSpace>, String> {
            let found = find(file, stop);
            if stop.load(Ordering::Acquire) {
                return Ok(None);
            }
            found.map(Some)
        }
    }

    fn find(file: &mut dyn DiskFile, stop: &AtomicBool) -> Result<FreeSpace, String> {
        let mut bytes = FileBytes(file);
        let (mut disk, layout, data) = super::data_partition(&mut bytes)?;
        let mut read = |at: u64, buf: &mut [u8]| {
            if stop.load(Ordering::Acquire) {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let end = at.checked_add(buf.len() as u64);
            if end.is_none_or(|end| end > data.len) {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            disk.read_exact_at(data.start + at, buf)
        };
        let free = dsa_ext4::free_space(&mut read, data.len)?;

        let units = |at: u64, len: u64| {
            let (start, end) = (at.next_multiple_of(UNIT), (at + len) / UNIT * UNIT);
            (start < end).then(|| (start, end - start))
        };
        let free: Vec<(u64, u64)> = free
            .into_iter()
            .filter_map(|(at, len)| units(data.start + at, len))
            .collect();
        let mut found = Vec::new();
        for &(at, len) in &free {
            let (mut at, end) = (at, at + len);
            while at < end {
                let within = at % layout.block_size;
                let part = (layout.block_size - within).min(end - at);
                if let Some(block) = layout.blocks[(at / layout.block_size) as usize] {
                    // Blocks are whole mebibytes both on the disk and in the file, so whole
                    // units of one are whole units of the other.
                    found.push((block + within, part));
                }
                at += part;
            }
        }
        found.sort_unstable();
        let mut ranges = Vec::new();
        for (at, len) in found {
            let mut from = at;
            while from < at + len {
                let part = (at + len - from).min(LARGEST);
                ranges.push(FreeRange {
                    at: from,
                    len: part,
                });
                from += part;
            }
        }
        Ok(FreeSpace { ranges, disk: free })
    }
}

/// The disk in the file whose bytes are `bytes`, where its blocks are, and where on it
/// `/data` is.
pub(super) fn data_partition<'a>(
    bytes: &'a mut dyn ReadAt,
) -> Result<(VirtualDisk<Stream<'a>>, Layout, gpt::Partition), String> {
    let file_bytes = bytes.len();
    let mut stream = Stream {
        source: bytes,
        at: 0,
    };
    let layout = vhdx::checked_layout(&mut stream, file_bytes).map_err(|e| e.to_string())?;
    if layout.logical_sector_size != gpt::SECTOR {
        return Err("the VHDX's sectors are not 512 bytes".into());
    }
    let mut disk = VirtualDisk::with_layout(stream, layout.clone());
    let table = &mut Stream {
        source: &mut disk,
        at: 0,
    };
    let data = gpt::checked_partitions(table, layout.virtual_size)
        .map_err(|e| format!("the partition table could not be read: {e}"))?
        .into_iter()
        .find(|p| p.name == DATA_PARTITION)
        .ok_or("there is no userdata partition")?;
    Ok((disk, layout, data))
}

/// Hands `write` what `/data`'s partition in `file` holds, `(offset in the partition, bytes)`,
/// in order, and returns the partition's length. What is not handed over reads as zeros. What
/// is free or in use is not looked at: this is for another program's eyes.
pub fn export_data(
    file: &mut dyn DiskFile,
    write: &mut dyn FnMut(u64, &[u8]) -> io::Result<()>,
) -> Result<u64, String> {
    let (_, layout, data) = data_partition(&mut FileBytes(file))?;
    let end = data.start + data.len;
    let mut buf = vec![0u8; CHUNK as usize];
    let first = data.start / layout.block_size;
    for (n, block) in layout.blocks.iter().enumerate().skip(first as usize) {
        let (Some(block), on_the_disk) = (*block, n as u64 * layout.block_size) else {
            continue;
        };
        // The part of the block that is the partition's.
        let from = data.start.max(on_the_disk);
        let to = end.min(on_the_disk + layout.block_size);
        if from >= to {
            continue;
        }
        let in_the_file = block + (from - on_the_disk);
        for (at, len) in held_in(file, in_the_file, to - from)? {
            let mut done = 0;
            while done < len {
                let part = &mut buf[..(len - done).min(CHUNK) as usize];
                file.read_at(at + done, part)
                    .map_err(|e| format!("reading the file at {}: {e}", at + done))?;
                let there = from - data.start + (at - in_the_file) + done;
                for (i, unit) in part.chunks(UNIT as usize).enumerate() {
                    if !is_zero(unit) {
                        write(there + i as u64 * UNIT, unit)
                            .map_err(|e| format!("writing what /data holds: {e}"))?;
                    }
                }
                done += part.len() as u64;
            }
        }
    }
    Ok(data.len)
}

/// Whether `file` looks like one [`release`] made holes in, when nothing remembers: whether of
/// more than one in ten of the blocks its table says are there it holds no more than one
/// [`UNIT`].
///
/// A release leaves such blocks, since what is free is mostly whole stretches. Without one
/// there are few: a block is there because the guest wrote into it, and Hyper-V takes it from
/// the table when the guest gives all of it back. On a disk in use for weeks, of 8,749 blocks,
/// 199 were like that before a release, and 6,982 would be after. That the file has holes says
/// nothing: in a sparse file Hyper-V's own blocks begin as holes.
pub fn looks_released(file: &mut dyn DiskFile) -> Result<bool, String> {
    let file_bytes = file.len();
    let layout = vhdx::checked_layout(
        &mut Stream {
            source: &mut FileBytes(file),
            at: 0,
        },
        file_bytes,
    )
    .map_err(|e| e.to_string())?;
    let (mut there, mut hollow) = (0u64, 0u64);
    for &at in layout.blocks.iter().flatten() {
        let held = held_in(file, at, layout.block_size)?;
        there += 1;
        hollow += u64::from(held.iter().map(|(_, len)| len).sum::<u64>() <= UNIT);
    }
    Ok(hollow * 10 > there)
}

/// What a run found and did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    /// What Android does not use of what the file holds or once held, in whole units.
    pub free_bytes: u64,
    /// What the file held of that when the run began, as far as it got.
    pub held_bytes: u64,
    /// Whether it got to the end, rather than that somebody wants the disk or the file is in
    /// too many pieces.
    pub finished: bool,
    /// Whether it ended because the file is near [`MOST_PIECES`].
    pub in_pieces: bool,
    /// How many pieces the file was in on its volume before, and after.
    pub pieces: (u64, u64),
}

/// Makes holes of what `file` holds and Android does not use. Before the first one it calls
/// `begin`, which makes sure the file is known from then on as one with holes in it, and
/// changes nothing when that fails. Ends early, with what was released
/// released, once `stop` is set: after the read or the release it is in.
///
/// An error says why the file was left alone, or where the run ended. What the file uses reads
/// the same either way.
pub fn release(
    file: &mut dyn DiskFile,
    stop: &AtomicBool,
    begin: &mut dyn FnMut() -> Result<(), String>,
) -> Result<Run, String> {
    run(file, stop, Some(begin))
}

/// What [`release`] would do, without changing `file`.
pub fn measure(file: &mut dyn DiskFile, stop: &AtomicBool) -> Result<Run, String> {
    run(file, stop, None)
}

fn run(
    file: &mut dyn DiskFile,
    stop: &AtomicBool,
    begin: Option<&mut dyn FnMut() -> Result<(), String>>,
) -> Result<Run, String> {
    let before = pieces(file)?;
    let mut run = Run {
        free_bytes: 0,
        held_bytes: 0,
        finished: false,
        in_pieces: false,
        pieces: (before, before),
    };
    let Some(free) = FreeSpace::find(file, stop)? else {
        return Ok(run);
    };
    run.free_bytes = free.ranges().iter().map(FreeRange::len).sum();
    // The long ones first, which give back the most for a hole.
    let mut ranges: Vec<&FreeRange> = free.ranges().iter().collect();
    ranges.sort_by_key(|range| std::cmp::Reverse(range.len()));
    match begin {
        None => {
            for range in ranges {
                run.held_bytes += held_bytes_in(file, range)?;
            }
            run.finished = true;
        }
        Some(begin) => {
            make_holes(file, stop, begin, &ranges, &mut run)?;
            run.pieces.1 = pieces(file)?;
        }
    }
    Ok(run)
}

fn make_holes(
    file: &mut dyn DiskFile,
    stop: &AtomicBool,
    begin: &mut dyn FnMut() -> Result<(), String>,
    ranges: &[&FreeRange],
    run: &mut Run,
) -> Result<(), String> {
    let mut begun = false;
    // The file is in no more pieces than this: a hole in one piece makes three of it at most.
    let mut most = run.pieces.0;
    for range in ranges {
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        let held = held_bytes_in(file, range)?;
        if held == 0 {
            continue;
        }
        if most + 2 > MOST_PIECES {
            most = pieces(file)?;
            if most + PIECES_LEFT > MOST_PIECES {
                run.in_pieces = true;
                return Ok(());
            }
        }
        if !begun {
            begin()?;
            begun = true;
        }
        file.release(range).map_err(|e| {
            format!(
                "giving back {} bytes of the file at {}: {e}",
                range.len(),
                range.at()
            )
        })?;
        most += 2;
        run.held_bytes += held;
    }
    run.finished = true;
    Ok(())
}

fn pieces(file: &mut dyn DiskFile) -> Result<u64, String> {
    file.pieces()
        .map_err(|e| format!("how many pieces the file is in could not be read: {e}"))
}

/// How much of `range` the file holds.
fn held_bytes_in(file: &mut dyn DiskFile, range: &FreeRange) -> Result<u64, String> {
    let held = held_in(file, range.at(), range.len())?;
    Ok(held.iter().map(|(_, len)| len).sum())
}

/// What `file` holds of the `len` bytes at `at`: whole units, in order, none twice.
fn held_in(file: &mut dyn DiskFile, at: u64, len: u64) -> Result<Vec<(u64, u64)>, String> {
    let end = at + len;
    let mut held = Vec::new();
    let mut from = at;
    for (a, l) in file
        .allocated(at, len)
        .map_err(|e| format!("what the file holds could not be read: {e}"))?
    {
        let first = (a / UNIT * UNIT).max(from);
        let last = a.saturating_add(l).next_multiple_of(UNIT).min(end);
        if first < last {
            held.push((first, last - first));
            from = last;
        }
    }
    Ok(held)
}

/// Whether every byte is zero. Folded a page at a time, which the compiler does many bytes at
/// once.
fn is_zero(bytes: &[u8]) -> bool {
    bytes
        .chunks(4096)
        .all(|page| page.iter().fold(0, |seen, byte| seen | byte) == 0)
}

/// Whether a unit at `at` is in one of `ranges`, `(offset, length)` in order.
fn is_in(ranges: &[(u64, u64)], at: u64) -> bool {
    let i = ranges.partition_point(|(start, len)| start + len <= at);
    ranges.get(i).is_some_and(|(start, _)| *start <= at)
}

/// A digest of every byte of `file` outside `free`, which was found in it: of each [`UNIT`]
/// that is not zero throughout, and where it is.
///
/// The same before and after [`release`] says that nothing outside `free` changed. It does not
/// say that `free` is right: what that calls free is what this leaves out, so a mistake in it
/// does not show here. Only a program that reads the file system for itself can say that, from
/// what [`export_data`] writes.
pub fn in_use_digest(file: &mut dyn DiskFile, free: &FreeSpace) -> Result<[u8; 32], String> {
    let free: Vec<(u64, u64)> = free.ranges().iter().map(|r| (r.at(), r.len())).collect();
    let mut digest = Sha256::new();
    digest.update(file.len().to_le_bytes());
    let file_bytes = file.len();
    // A hole reads as zeros, which are left out as zeros that are there are.
    for (at, len) in held_in(file, 0, file_bytes)? {
        digest_units(file, (at, len), at, &free, &mut digest)?;
    }
    Ok(digest.finalize().into())
}

/// Adds the units of `part` of `file`, `(offset, length)`, to `digest` as if they were at `at`
/// of what `free` is of, without those that are zero or in `free`.
fn digest_units(
    file: &mut dyn DiskFile,
    part: (u64, u64),
    at: u64,
    free: &[(u64, u64)],
    digest: &mut Sha256,
) -> Result<(), String> {
    let (start, len) = part;
    let mut buf = vec![0u8; len.min(CHUNK) as usize];
    let mut done = 0;
    while done < len {
        let chunk = &mut buf[..(len - done).min(CHUNK) as usize];
        file.read_at(start + done, chunk)
            .map_err(|e| format!("reading the file at {}: {e}", start + done))?;
        for (i, unit) in chunk.chunks(UNIT as usize).enumerate() {
            let at = at + done + i as u64 * UNIT;
            if !is_zero(unit) && !is_in(free, at) {
                digest.update(at.to_le_bytes());
                digest.update(unit);
            }
        }
        done += chunk.len() as u64;
    }
    Ok(())
}

/// A digest of what the disk in `file` holds outside `free`, which was found in it. Two files
/// have the same one when what their disks use reads the same, wherever their blocks are, so
/// it is the same before and after a compaction too. Like [`in_use_digest`], it says nothing of
/// whether `free` is right.
pub fn contents_digest(file: &mut dyn DiskFile, free: &FreeSpace) -> Result<[u8; 32], String> {
    let file_bytes = file.len();
    let layout = vhdx::checked_layout(
        &mut Stream {
            source: &mut FileBytes(file),
            at: 0,
        },
        file_bytes,
    )
    .map_err(|e| e.to_string())?;
    let mut digest = Sha256::new();
    digest.update(layout.virtual_size.to_le_bytes());
    for (block, at) in layout.blocks.iter().enumerate() {
        let Some(at) = *at else { continue };
        let on_the_disk = block as u64 * layout.block_size;
        for (from, len) in held_in(file, at, layout.block_size)? {
            digest_units(
                file,
                (from, len),
                on_the_disk + (from - at),
                free.on_the_disk(),
                &mut digest,
            )?;
        }
    }
    Ok(digest.finalize().into())
}

/// A [`DiskFile`]'s bytes.
pub(super) struct FileBytes<'a>(pub(super) &'a mut dyn DiskFile);

impl ReadAt for FileBytes<'_> {
    fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read_at(offset, buf)
    }
    fn len(&self) -> u64 {
        self.0.len()
    }
}

/// Something read at any offset, read from its start on.
pub(super) struct Stream<'a> {
    pub(super) source: &'a mut dyn ReadAt,
    pub(super) at: u64,
}

impl Read for Stream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.source.len().saturating_sub(self.at);
        let len = (buf.len() as u64).min(left) as usize;
        self.source.read_exact_at(self.at, &mut buf[..len])?;
        self.at += len as u64;
        Ok(len)
    }
}

impl Seek for Stream<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
            SeekFrom::End(by) => self.source.len().checked_add_signed(by),
        }
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.at)
    }
}

#[cfg(any(test, feature = "test-images"))]
pub mod test_image;
#[cfg(test)]
mod tests;
