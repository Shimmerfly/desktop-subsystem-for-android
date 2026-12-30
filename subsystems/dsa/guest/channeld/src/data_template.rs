//! A new `/data` made small: the image carries an 8 GiB ext4 ([`TEMPLATE`]), made by the
//! image's build with the same tools and arguments as Android's own format of `/data`, and this
//! lays it on a wiped `userdata` partition before `/data` is mounted.
//!
//! `/data` keeps only names and attributes in its ext4 (the files' bytes are files of the host),
//! so a journal and inode tables sized after the host's volume would only take the host's disk.
//! `dsa-channeld --data-fill` grows the template to its partition once it is mounted
//! ([`crate::data_fill`]), and it keeps the template's journal at any size. It writes only a
//! partition fs_mgr would format: one whose first 4 KiB are all
//! zeros or all ones ([`is_wiped`], as fs_mgr's `partition_wiped` reads it). A partition with
//! anything else on it is never written. fs_mgr then finds a valid ext4 and mounts it, turning
//! on encryption, quotas and its reserved blocks with `tune2fs` as it does for any `/data`.
//!
//! The template is an Android sparse image ([`lay_template`]): the blocks it holds are written,
//! the ranges it leaves out are left as they are (a fresh ext4 reads none of them), and the
//! ranges it fills with zeros (the journal) are zeroed only where the partition does not read
//! as zeros already, so the host's disk file grows by what the file system holds, about a
//! megabyte, not by the journal. The first block, which holds the superblock, is written last, once
//! all the rest is on the disk, so a template cut short, by a lost power too, leaves a partition
//! fs_mgr still sees as wiped. Each install gets a
//! UUID of its own, and the group descriptors the checksums for it ([`crate::ext4_groups`]).

use std::io::{self, Read};

use crate::data_checkpoint;
use crate::ext4_groups::{self, BlockDevice, Layout, SUPERBLOCK_BYTES, SUPERBLOCK_OFFSET};

/// The command line mode init runs before `/data` is mounted.
pub const MODE: &str = "--data-template";
/// The template, in the vendor image.
pub const TEMPLATE: &str = "/vendor/etc/dsa/userdata-8g.img";
/// How much of the partition's start fs_mgr reads to decide it is wiped.
pub const WIPED_PROBE: usize = 4096;

const SPARSE_MAGIC: u32 = 0xED26_FF3A;
const CHUNK_RAW: u16 = 0xCAC1;
const CHUNK_FILL: u16 = 0xCAC2;
const CHUNK_DONT_CARE: u16 = 0xCAC3;
const CHUNK_CRC32: u16 = 0xCAC4;
/// What is read and written at a time.
const PIECE: usize = 1 << 20;

/// Whether `head`, the first [`WIPED_PROBE`] bytes of a partition, says it is wiped: all
/// zeros or all ones, as fs_mgr reads it before it formats.
pub fn is_wiped(head: &[u8]) -> bool {
    head.iter().all(|&b| b == 0) || head.iter().all(|&b| b == 0xFF)
}

/// What [`lay_template`] wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Laid {
    /// The file system's size.
    pub fs_bytes: u64,
    /// The bytes written to the partition.
    pub written_bytes: u64,
}

fn u16_le(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn read_exact(from: &mut dyn Read, buf: &mut [u8], what: &str) -> Result<(), String> {
    from.read_exact(buf)
        .map_err(|e| format!("the template's {what} could not be read: {e}"))
}

fn skip(from: &mut dyn Read, bytes: u64, what: &str) -> Result<(), String> {
    let copied = io::copy(&mut from.take(bytes), &mut io::sink())
        .map_err(|e| format!("the template's {what} could not be read: {e}"))?;
    if copied != bytes {
        return Err(format!("the template ends inside its {what}"));
    }
    Ok(())
}

/// Lays the sparse image `template` on `device`, a partition of `partition_bytes`, and gives
/// the file system the UUID `uuid`. The partition must have been found wiped.
pub fn lay_template(
    device: &mut dyn BlockDevice,
    partition_bytes: u64,
    template: &mut dyn Read,
    uuid: [u8; 16],
) -> Result<Laid, String> {
    let mut header = [0u8; 28];
    read_exact(template, &mut header, "header")?;
    if u32_le(&header, 0) != SPARSE_MAGIC || u16_le(&header, 4) != 1 {
        return Err("the template is not an Android sparse image".into());
    }
    let file_header = u64::from(u16_le(&header, 8));
    let chunk_header = u64::from(u16_le(&header, 10));
    let block = u64::from(u32_le(&header, 12));
    let blocks = u64::from(u32_le(&header, 16));
    let chunks = u32_le(&header, 20);
    if file_header < 28 || chunk_header < 12 || block == 0 || block % 4096 != 0 {
        return Err("the template's sparse header is not one this reads".into());
    }
    skip(template, file_header - 28, "header")?;
    let fs_bytes = blocks * block;
    if fs_bytes > partition_bytes {
        return Err(format!(
            "the template's {} MiB do not fit the {} MiB partition",
            fs_bytes >> 20,
            partition_bytes >> 20
        ));
    }
    // The first block holds the superblock: it is written last.
    let mut first = vec![0u8; block as usize];
    let mut written = 0u64;
    let mut at = 0u64;
    let mut buf = vec![0u8; PIECE];
    for _ in 0..chunks {
        let mut head = [0u8; 12];
        read_exact(template, &mut head, "chunk header")?;
        skip(template, chunk_header - 12, "chunk header")?;
        let kind = u16_le(&head, 0);
        let len = u64::from(u32_le(&head, 4)) * block;
        let total = u64::from(u32_le(&head, 8));
        if at + len > fs_bytes && kind != CHUNK_CRC32 {
            return Err("a chunk of the template runs past its end".into());
        }
        match kind {
            CHUNK_RAW => {
                if total != chunk_header + len {
                    return Err("a data chunk of the template has the wrong size".into());
                }
                let mut done = 0u64;
                while done < len {
                    let n = (len - done).min(PIECE as u64) as usize;
                    read_exact(template, &mut buf[..n], "data")?;
                    let mut offset = at + done;
                    let mut piece = &buf[..n];
                    if offset < block {
                        let keep = ((block - offset) as usize).min(piece.len());
                        first[offset as usize..offset as usize + keep]
                            .copy_from_slice(&piece[..keep]);
                        piece = &piece[keep..];
                        offset += keep as u64;
                    }
                    if !piece.is_empty() {
                        device
                            .write_at(offset, piece)
                            .map_err(|e| format!("/data's partition could not be written: {e}"))?;
                        written += piece.len() as u64;
                    }
                    done += n as u64;
                }
            }
            CHUNK_FILL => {
                let mut pattern = [0u8; 4];
                read_exact(template, &mut pattern, "fill chunk")?;
                skip(
                    template,
                    total.saturating_sub(chunk_header + 4),
                    "fill chunk",
                )?;
                written += fill(device, at, len, pattern, &mut first, block, &mut buf)?;
            }
            CHUNK_DONT_CARE => skip(template, total.saturating_sub(chunk_header), "chunk")?,
            CHUNK_CRC32 => {
                skip(
                    template,
                    total.saturating_sub(chunk_header),
                    "checksum chunk",
                )?;
                continue;
            }
            other => {
                return Err(format!(
                    "the template has a chunk of unknown type {other:#x}"
                ))
            }
        }
        at += len;
    }
    if at != fs_bytes {
        return Err("the template's chunks do not cover the size it gives".into());
    }
    written += new_identity(device, &mut first, uuid)?;
    // The disk may keep what it is given in any order: without this a lost power could leave the
    // superblock of a file system whose descriptors never came.
    device
        .flush()
        .map_err(|e| format!("/data's new file system could not be put on the disk: {e}"))?;
    device
        .write_at(0, &first)
        .map_err(|e| format!("/data's superblock could not be written: {e}"))?;
    device
        .flush()
        .map_err(|e| format!("/data's new file system could not be put on the disk: {e}"))?;
    Ok(Laid {
        fs_bytes,
        written_bytes: written + block,
    })
}

/// Fills `len` bytes at `at` with `pattern`. Zeros are written only where the partition does
/// not read as zeros already; the first block goes to `first`.
fn fill(
    device: &mut dyn BlockDevice,
    at: u64,
    len: u64,
    pattern: [u8; 4],
    first: &mut [u8],
    block: u64,
    buf: &mut [u8],
) -> Result<u64, String> {
    let started = std::time::Instant::now();
    let mut written = 0u64;
    let mut done = 0u64;
    let filled = pattern.repeat((buf.len() as u64).min(len) as usize / pattern.len());
    if pattern == [0; 4] {
        // The part in the first block goes to `first`; the rest is the device's zero range,
        // so nothing is read back and nothing is written where the host keeps no bytes.
        if at < block {
            let keep = (block - at).min(len) as usize;
            first[at as usize..at as usize + keep].copy_from_slice(&filled[..keep]);
            done = keep as u64;
        }
        if done == len {
            return Ok(0);
        }
        match device.zero(at + done, len - done) {
            Ok(()) => {
                eprintln!(
                    "dsa-channeld: zeroed {} MiB of /data's template by the device in {} ms",
                    len >> 20,
                    started.elapsed().as_millis()
                );
                return Ok(0);
            }
            Err(e) => eprintln!(
                "dsa-channeld: /data's partition has no zero range ({e}), so the template's \
                 zeros are read back"
            ),
        }
        done = 0;
    }
    while done < len {
        let mut offset = at + done;
        let mut n = (len - done).min(buf.len() as u64) as usize;
        done += n as u64;
        if offset < block {
            let keep = ((block - offset) as usize).min(n);
            first[offset as usize..offset as usize + keep].copy_from_slice(&filled[..keep]);
            offset += keep as u64;
            n -= keep;
            if n == 0 {
                continue;
            }
        }
        if pattern == [0; 4] {
            device
                .read_at(offset, &mut buf[..n])
                .map_err(|e| format!("/data's partition could not be read: {e}"))?;
            if buf[..n].iter().all(|&b| b == 0) {
                continue;
            }
        }
        device
            .write_at(offset, &filled[..n])
            .map_err(|e| format!("/data's partition could not be written: {e}"))?;
        written += n as u64;
    }
    eprintln!(
        "dsa-channeld: filled {} MiB of /data's template in {} ms, {} MiB of it written",
        len >> 20,
        started.elapsed().as_millis(),
        written >> 20
    );
    Ok(written)
}

/// Gives the file system laid on `device`, whose first block is still `first`, the UUID
/// `uuid`: in its superblock, in every backup of it, and in the checksum of every group
/// descriptor, primary and backup. Returns the bytes written.
fn new_identity(
    device: &mut dyn BlockDevice,
    first: &mut [u8],
    uuid: [u8; 16],
) -> Result<u64, String> {
    let sb_at = SUPERBLOCK_OFFSET as usize;
    if first.len() < sb_at + SUPERBLOCK_BYTES {
        return Err("the template's first block does not hold its superblock".into());
    }
    let old = Layout::parse(&first[sb_at..sb_at + SUPERBLOCK_BYTES])?;
    if old.meta_bg {
        return Err("the template uses meta_bg, which this does not lay".into());
    }
    let block = old.block_bytes as usize;
    let table_blocks = old.desc_blocks() as usize;
    let mut table = vec![0u8; table_blocks * block];
    device
        .read_at(old.table_offset(), &mut table)
        .map_err(|e| format!("the template's group descriptors could not be read back: {e}"))?;
    let mut sb = first[sb_at..sb_at + SUPERBLOCK_BYTES].to_vec();
    let mut renamed = ext4_groups::with_new_uuid(&mut sb, &table, uuid)?;
    renamed.resize(table_blocks * block, 0);
    renamed[old.table_bytes()..].copy_from_slice(&table[old.table_bytes()..]);
    first[sb_at..sb_at + SUPERBLOCK_BYTES].copy_from_slice(&sb);
    let mut written = 0u64;
    device
        .write_at(old.table_offset(), &renamed)
        .map_err(|e| format!("the group descriptors could not be written: {e}"))?;
    written += renamed.len() as u64;
    for group in 1..u64::from(old.groups) {
        if !old.has_super(group) {
            continue;
        }
        let start = (old.first_data_block + group * old.blocks_per_group) * old.block_bytes;
        let mut backup = vec![0u8; SUPERBLOCK_BYTES];
        device
            .read_at(start, &mut backup)
            .map_err(|e| format!("group {group}'s superblock backup could not be read: {e}"))?;
        ext4_groups::set_superblock_uuid(&mut backup, uuid)
            .map_err(|e| format!("group {group}'s superblock backup: {e}"))?;
        device
            .write_at(start, &backup)
            .and_then(|()| device.write_at(start + old.block_bytes, &renamed))
            .map_err(|e| format!("group {group}'s backups could not be written: {e}"))?;
        written += (SUPERBLOCK_BYTES + renamed.len()) as u64;
    }
    Ok(written)
}

/// A UUID of the kind mke2fs makes: random, version 4.
pub fn random_uuid() -> io::Result<[u8; 16]> {
    let mut uuid = [0u8; 16];
    fill_random(&mut uuid)?;
    uuid[6] = (uuid[6] & 0x0F) | 0x40;
    uuid[8] = (uuid[8] & 0x3F) | 0x80;
    Ok(uuid)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn fill_random(buf: &mut [u8]) -> io::Result<()> {
    let mut got = 0;
    while got < buf.len() {
        // SAFETY: a buffer of the length given; getrandom writes at most that.
        let n = unsafe { libc::getrandom(buf[got..].as_mut_ptr().cast(), buf.len() - got, 0) };
        if n < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        got += n as usize;
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn fill_random(buf: &mut [u8]) -> io::Result<()> {
    use std::hash::{BuildHasher, Hasher};
    for chunk in buf.chunks_mut(8) {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_usize(chunk.as_ptr() as usize);
        chunk.copy_from_slice(&hasher.finish().to_le_bytes()[..chunk.len()]);
    }
    Ok(())
}

/// The boot's step ([`MODE`]): lays [`TEMPLATE`] (`template` opens it) on `/data`'s partition
/// (`device` opens it) when that is wiped, and says what it did to `say`. Returns the exit status: 0 whatever happened, since fs_mgr formats a
/// partition this left wiped, as before.
///
/// This program reads the partition's start in every boot, so it also says what else the partition needs
/// before its mount. An ext4 that was unmounted cleanly has no journal to replay: what is left is to give
/// back the inode tables an older disk zeroed, which is done here ([`ext4_groups::give_back`]). On any other
/// `replay` lets init replay the journal first, and the tables wait for the next start. A partition that
/// holds what `/data` was before an update is left alone ([`data_checkpoint`]).
pub fn run<T: Read, D: BlockDevice>(
    template: impl FnOnce() -> io::Result<T>,
    device: impl FnOnce() -> io::Result<D>,
    replay: impl FnOnce() -> Result<(), String>,
    say: &dyn Fn(&str),
) -> i32 {
    let mut device = match device() {
        Ok(device) => device,
        Err(e) => {
            say(&format!(
                "disk: /data's partition could not be opened to lay the small file system, so \
                 a wiped one is formatted whole: {e}"
            ));
            return 0;
        }
    };
    let mut head = vec![0u8; WIPED_PROBE];
    if let Err(e) = device.read_at(0, &mut head) {
        say(&format!(
            "disk: /data's partition could not be read, so it is left as it is: {e}"
        ));
        return 0;
    }
    if data_checkpoint::is_held(&head) {
        say(
            "disk: /data's partition holds what /data was before an update that did not start, so \
             it is left as it is until vold has put that back",
        );
        return 0;
    }
    if !is_wiped(&head) {
        let clean = dsa_ext4::left_unclean(&mut |at, buf| device.read_at(at, buf)) == Ok(None);
        if clean {
            ext4_groups::give_back(&mut device, say);
        } else if let Err(why) = replay() {
            say(&format!(
                "disk: /data's journal is not replayed ahead of its mount: {why}"
            ));
        }
        return 0;
    }
    let laid = (|| {
        let size = device
            .size()
            .map_err(|e| format!("its size could not be read: {e}"))?;
        let mut template =
            template().map_err(|e| format!("{TEMPLATE} could not be opened: {e}"))?;
        let uuid = random_uuid().map_err(|e| format!("no UUID could be made: {e}"))?;
        lay_template(&mut device, size, &mut template, uuid)
    })();
    match laid {
        Ok(laid) => say(&format!(
            "disk: laid a {} MiB file system on the wiped /data, {} KiB written; it grows to \
             its partition once it is mounted",
            laid.fs_bytes >> 20,
            laid.written_bytes >> 10
        )),
        Err(why) => say(&format!(
            "disk: the small file system could not be laid on the wiped /data, so fs_mgr \
             formats it whole: {why}"
        )),
    }
    0
}
