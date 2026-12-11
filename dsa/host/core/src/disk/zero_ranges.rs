//! The zeros of the user's disk file that are in it for nothing, given back after Android stops.
//!
//! A VHDX gives its host back only whole payload blocks, and the user's disk has blocks of
//! 16 MiB. A discard of less, as of one group's 4 MiB inode table, changes nothing in the file,
//! and neither does a compaction, which drops only blocks that are zero throughout. An older
//! DSA let ext4 write zeros over every inode table, so such a disk holds gigabytes of them,
//! next to the few bytes of bitmap that keep each block in use.
//!
//! [`release`] finds the part of each inode table past the inodes in use, by the group
//! descriptors inside the VHDX, and makes holes of it in the sparse disk file. The descriptors
//! only say where to look. What is released is what was read as zeros:
//!
//! - Each [`UNIT`] is read, and only one that is zero throughout is released. A hole reads as
//!   zeros, so the file's every byte reads as before: to the VHDX's reader, to ext4, after a
//!   mistake in any of the parsing, and after an interruption at any point.
//! - A [`ZeroRange`] is only ever made by the read that saw its zeros, and is all that
//!   [`DiskFile::release`] takes. So no range can be released that was not read.
//! - The host keeps every other program from opening the file from before the read until after
//!   the release, so nothing is written in between (see [`DiskFile`]).
//! - Nothing is looked for in a file that is not exactly what is expected: see
//!   [`crate::vhdx::checked_layout`] and [`dsa_ext4::unused_tables`].
//!
//! Only what the file still holds is read, so a run that was interrupted goes on where it was,
//! and a run with nothing left reads only the descriptors. [`super::space::Returned`] remembers
//! between stops what a finished run left, so it is not read again.

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};

use crate::vhdx::{self, ReadAt, VirtualDisk};

pub use verified::ZeroRange;

/// What is read and released at a time: the least NTFS makes a hole of in a sparse file.
pub const UNIT: u64 = 64 << 10;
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
    /// Makes a hole of `range`.
    fn release(&mut self, range: &ZeroRange) -> io::Result<()>;
}

/// The one way to a [`ZeroRange`].
mod verified {
    use super::{DiskFile, UNIT};
    use std::io;

    /// A part of the disk file that was read and holds only zeros. Made by `zero_ranges`
    /// alone.
    #[derive(Debug)]
    pub struct ZeroRange {
        at: u64,
        len: u64,
    }

    impl ZeroRange {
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

    /// Whether every byte is zero. Folded a page at a time, which the compiler does many bytes
    /// at once.
    pub fn is_zero(bytes: &[u8]) -> bool {
        bytes
            .chunks(4096)
            .all(|page| page.iter().fold(0, |seen, byte| seen | byte) == 0)
    }

    /// Reads whole units of `file` from `at` into `buf`, and returns those that are zero
    /// throughout, neighbours joined.
    pub fn zero_ranges(
        file: &mut dyn DiskFile,
        at: u64,
        buf: &mut [u8],
    ) -> io::Result<Vec<ZeroRange>> {
        if at % UNIT != 0 || buf.len() as u64 % UNIT != 0 {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        file.read_at(at, buf)?;
        let mut ranges: Vec<ZeroRange> = Vec::new();
        for (i, unit) in buf.chunks_exact(UNIT as usize).enumerate() {
            if !is_zero(unit) {
                continue;
            }
            let at = at + i as u64 * UNIT;
            match ranges.last_mut() {
                Some(last) if last.end() == at => last.len += UNIT,
                _ => ranges.push(ZeroRange { at, len: UNIT }),
            }
        }
        Ok(ranges)
    }
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The file holds no more of the tables than the last finished run left, so nothing was
    /// read.
    NothingNew,
    /// Everything was read.
    Finished,
    /// Somebody wants the disk.
    Stopped,
}

/// What a run found and did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    /// The part of the inode tables past the inodes in use, in whole units in the VHDX's blocks.
    pub unused_bytes: u64,
    /// What the file held of that when the run began.
    pub held_bytes: u64,
    /// What was zero, and released.
    pub zero_bytes: u64,
    /// What was not zero, and left alone.
    pub written_bytes: u64,
    pub end: End,
}

impl Run {
    /// What the file holds of the unused tables after a run that looked at all of them: what
    /// the next run is told as `known`.
    pub fn left(&self) -> Option<u64> {
        match self.end {
            End::NothingNew => Some(self.held_bytes),
            End::Finished => Some(self.written_bytes),
            End::Stopped => None,
        }
    }
}

/// Releases the zeros of the unused inode tables in `file`, unless the file holds no more of
/// those tables than `known`, what the last finished run left. Ends early, with what was
/// released released, once `stop` is set: after the read of a mebibyte it is in, or of the
/// tables that say where to look.
///
/// An error says why the file was left alone, or where the run ended. The file reads the same
/// either way.
pub fn release(
    file: &mut dyn DiskFile,
    known: Option<u64>,
    stop: &AtomicBool,
) -> Result<Run, String> {
    run(file, known, stop, &mut |file, range| file.release(range))
}

/// What [`release`] would do, without changing `file`.
pub fn measure(file: &mut dyn DiskFile, stop: &AtomicBool) -> Result<Run, String> {
    run(file, None, stop, &mut |_, _| Ok(()))
}

/// What a run does with each range of zeros.
type WithZeros<'a> = dyn FnMut(&mut dyn DiskFile, &ZeroRange) -> io::Result<()> + 'a;

fn run(
    file: &mut dyn DiskFile,
    known: Option<u64>,
    stop: &AtomicBool,
    with: &mut WithZeros,
) -> Result<Run, String> {
    let unused = unused_ranges(file)?;
    let mut run = Run {
        unused_bytes: unused.iter().map(|(_, len)| len).sum(),
        held_bytes: 0,
        zero_bytes: 0,
        written_bytes: 0,
        end: End::Stopped,
    };
    let mut held = Vec::new();
    for (at, len) in unused {
        if stop.load(Ordering::Acquire) {
            return Ok(run);
        }
        let mut from = at;
        for (a, l) in file
            .allocated(at, len)
            .map_err(|e| format!("what the file holds could not be read: {e}"))?
        {
            // Whole units, within the range asked about, none twice.
            let first = (a / UNIT * UNIT).max(from);
            let end = a.saturating_add(l).min(at + len).next_multiple_of(UNIT);
            if first < end {
                held.push((first, end - first));
                run.held_bytes += end - first;
                from = end;
            }
        }
    }
    if known.is_some_and(|known| run.held_bytes <= known) {
        run.end = End::NothingNew;
        return Ok(run);
    }
    let mut buf = vec![0u8; CHUNK as usize];
    for (at, len) in held {
        let mut at = at;
        let end = at + len;
        while at < end {
            if stop.load(Ordering::Acquire) {
                return Ok(run);
            }
            let part = (end - at).min(CHUNK);
            let mut zero = 0;
            for range in verified::zero_ranges(file, at, &mut buf[..part as usize])
                .map_err(|e| format!("reading the file at {at}: {e}"))?
            {
                with(file, &range).map_err(|e| {
                    format!(
                        "giving back {} bytes of the file at {}: {e}",
                        range.len(),
                        range.at()
                    )
                })?;
                zero += range.len();
            }
            run.zero_bytes += zero;
            run.written_bytes += part - zero;
            at += part;
        }
    }
    run.end = End::Finished;
    Ok(run)
}

/// The parts of `file` that hold the unused part of `/data`'s inode tables: whole units in
/// fully present payload blocks, in the file's order, adjacent ones joined.
fn unused_ranges(file: &mut dyn DiskFile) -> Result<Vec<(u64, u64)>, String> {
    let file_bytes = file.len();
    let mut bytes = FileBytes(file);
    let mut stream = Stream {
        source: &mut bytes,
        at: 0,
    };
    let layout = vhdx::checked_layout(&mut stream, file_bytes).map_err(|e| e.to_string())?;
    if layout.logical_sector_size != super::gpt::SECTOR {
        return Err("the VHDX's sectors are not 512 bytes".into());
    }
    let mut disk = VirtualDisk::with_layout(stream, layout.clone());
    let data = super::gpt::partitions(&mut Stream {
        source: &mut disk,
        at: 0,
    })
    .map_err(|e| format!("the partition table could not be read: {e}"))?
    .into_iter()
    .find(|p| p.name == super::DATA_PARTITION)
    .ok_or("there is no userdata partition")?;
    if data
        .start
        .checked_add(data.len)
        .is_none_or(|end| end > layout.virtual_size)
    {
        return Err("the userdata partition runs past the disk".into());
    }
    let mut read = |at: u64, buf: &mut [u8]| {
        let end = at.checked_add(buf.len() as u64);
        if end.is_none_or(|end| end > data.len) {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        disk.read_exact_at(data.start + at, buf)
    };
    let sb = dsa_ext4::read_superblock(&mut read)?;
    let ext4 = dsa_ext4::Layout::parse(&sb)?;
    ext4.check_within(&sb, data.len)?;
    let table = dsa_ext4::read_descriptors(&ext4, &mut read)?;
    let mut ranges = Vec::new();
    for (at, len) in dsa_ext4::unused_tables(&ext4, &table)? {
        // Blocks are whole mebibytes both on the disk and in the file, so whole units of one
        // are whole units of the other.
        let end = (data.start + at + len) / UNIT * UNIT;
        let mut at = (data.start + at).next_multiple_of(UNIT);
        while at < end {
            let within = at % layout.block_size;
            let part = (layout.block_size - within).min(end - at);
            if let Some(block) = layout.blocks[(at / layout.block_size) as usize] {
                ranges.push((block + within, part));
            }
            at += part;
        }
    }
    ranges.sort_unstable();
    let mut joined: Vec<(u64, u64)> = Vec::new();
    for (at, len) in ranges {
        match joined.last_mut() {
            Some((start, l)) if *start + *l == at => *l += len,
            _ => joined.push((at, len)),
        }
    }
    Ok(joined)
}

/// A digest of what the virtual disk in `file` holds: of each [`UNIT`] that is not zero
/// throughout, and where it is. Two files have the same one when their disks read the same,
/// wherever their blocks are and whatever is a hole, so it is the same before and after
/// [`release`] and a compaction. Reads every block in the file, the holes included.
pub fn contents_digest(file: &mut dyn DiskFile) -> Result<[u8; 32], String> {
    let file_bytes = file.len();
    let mut bytes = FileBytes(file);
    let layout = vhdx::checked_layout(
        &mut Stream {
            source: &mut bytes,
            at: 0,
        },
        file_bytes,
    )
    .map_err(|e| e.to_string())?;
    let mut digest = Sha256::new();
    digest.update(layout.virtual_size.to_le_bytes());
    let mut buf = vec![0u8; CHUNK as usize];
    for (block, at) in layout.blocks.iter().enumerate() {
        let Some(block_at) = *at else { continue };
        for chunk in 0..layout.block_size / CHUNK {
            let at = block_at + chunk * CHUNK;
            bytes
                .read_exact_at(at, &mut buf)
                .map_err(|e| format!("reading the file at {at}: {e}"))?;
            let start = block as u64 * layout.block_size + chunk * CHUNK;
            for (i, unit) in buf.chunks_exact(UNIT as usize).enumerate() {
                if !verified::is_zero(unit) {
                    digest.update((start + i as u64 * UNIT).to_le_bytes());
                    digest.update(unit);
                }
            }
        }
    }
    Ok(digest.finalize().into())
}

/// The SHA-256 of `file` itself, every byte of it, as any other tool computes it: the same
/// before and after [`release`], whatever this understands of the file. A compaction changes
/// it; [`contents_digest`] is for that.
pub fn file_digest(file: &mut dyn DiskFile) -> Result<[u8; 32], String> {
    let mut digest = Sha256::new();
    let mut buf = vec![0u8; CHUNK as usize];
    let mut at = 0;
    while at < file.len() {
        let part = &mut buf[..(file.len() - at).min(CHUNK) as usize];
        file.read_at(at, part)
            .map_err(|e| format!("reading the file at {at}: {e}"))?;
        digest.update(&*part);
        at += part.len() as u64;
    }
    Ok(digest.finalize().into())
}

/// A [`DiskFile`]'s bytes.
struct FileBytes<'a>(&'a mut dyn DiskFile);

impl ReadAt for FileBytes<'_> {
    fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read_at(offset, buf)
    }
    fn len(&self) -> u64 {
        self.0.len()
    }
}

/// Something read at any offset, read from its start on.
struct Stream<'a> {
    source: &'a mut dyn ReadAt,
    at: u64,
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
