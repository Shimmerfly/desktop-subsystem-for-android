//! GUID partition tables: finding a disk's partitions by name and copying them between
//! disks.
//!
//! A user's Android disk and the image's disk template have the same partitions. When the
//! image changes, the partitions that hold Android itself (`super` and the verified boot
//! data) are copied from the new template into the user's disk, and the ones that hold the
//! user's data (`misc`, `metadata`, `userdata`) stay. This module does that on anything that
//! reads and writes like a disk, so it is tested on files; the hosts run it on the disks they
//! open (attached VHDX disks on Windows, raw files elsewhere).

use std::io::{self, Read, Seek, SeekFrom, Write};

/// The sector size of every disk DSA makes.
pub const SECTOR: u64 = 512;

/// One partition: its name and where it lies, in bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partition {
    pub name: String,
    pub start: u64,
    pub len: u64,
}

fn invalid(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.into())
}

/// How much of the start of a disk [`is_blank`] reads: the partition table, or the
/// superblock of a file system written straight onto the disk, is well within it.
const BLANK_PROBE: usize = 1 << 20;

/// Whether nothing was ever written to the start of `disk`: no partition table and no file
/// system. A disk created before any image was there to copy is blank, and holds no data.
pub fn is_blank(disk: &mut (impl Read + Seek)) -> io::Result<bool> {
    let mut start = vec![0u8; BLANK_PROBE];
    disk.seek(SeekFrom::Start(0))?;
    let mut read = 0;
    while read < start.len() {
        match disk.read(&mut start[read..])? {
            0 => break,
            n => read += n,
        }
    }
    Ok(start[..read].iter().all(|&b| b == 0))
}

/// Reads the partition table of `disk`.
pub fn partitions(disk: &mut (impl Read + Seek)) -> io::Result<Vec<Partition>> {
    let mut header = [0u8; SECTOR as usize];
    disk.seek(SeekFrom::Start(SECTOR))?;
    disk.read_exact(&mut header)?;
    if &header[0..8] != b"EFI PART" {
        return Err(invalid("the disk has no GUID partition table"));
    }
    let entries_lba = u64::from_le_bytes(header[72..80].try_into().unwrap());
    let count = u32::from_le_bytes(header[80..84].try_into().unwrap()) as usize;
    let entry_size = u32::from_le_bytes(header[84..88].try_into().unwrap()) as usize;
    if !(128..=4096).contains(&entry_size) || count > 1024 {
        return Err(invalid(
            "the partition table's entry size or count is not plausible",
        ));
    }
    // Read whole sectors, which raw disk devices require.
    let bytes = (count * entry_size).div_ceil(SECTOR as usize) * SECTOR as usize;
    let mut table = vec![0u8; bytes];
    let entries_offset = entries_lba
        .checked_mul(SECTOR)
        .ok_or_else(|| invalid("partition table location overflows"))?;
    disk.seek(SeekFrom::Start(entries_offset))?;
    disk.read_exact(&mut table)?;
    let mut found = Vec::new();
    for entry in table.chunks(entry_size).take(count) {
        if entry[0..16].iter().all(|&b| b == 0) {
            continue;
        }
        let first = u64::from_le_bytes(entry[32..40].try_into().unwrap());
        let last = u64::from_le_bytes(entry[40..48].try_into().unwrap());
        if last < first {
            return Err(invalid("partition last sector is before first sector"));
        }
        let sectors = last
            .checked_sub(first)
            .and_then(|diff| diff.checked_add(1))
            .ok_or_else(|| invalid("partition sector count overflows"))?;
        let len = sectors
            .checked_mul(SECTOR)
            .ok_or_else(|| invalid("partition length in bytes overflows"))?;
        let start = first
            .checked_mul(SECTOR)
            .ok_or_else(|| invalid("partition start in bytes overflows"))?;
        let units: Vec<u16> = entry[56..128]
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&u| u != 0)
            .collect();
        found.push(Partition {
            name: String::from_utf16_lossy(&units),
            start,
            len,
        });
    }
    Ok(found)
}

/// [`partitions`] for a caller that destroys what the table says nobody uses: everything the
/// table of a disk of `disk_bytes` says of itself is checked, and anything unexpected is
/// refused. Both headers and both copies of the entries have to carry their checksums and to
/// agree, no two partitions may overlap, lie outside what the headers say is usable, or have
/// one name or identity.
pub fn checked_partitions(
    disk: &mut (impl Read + Seek),
    disk_bytes: u64,
) -> io::Result<Vec<Partition>> {
    let (primary, entries) = checked_table(disk, 1)?;
    let u64_at = |h: &[u8], at: usize| u64::from_le_bytes(h[at..at + 8].try_into().unwrap());
    let backup_lba = u64_at(&primary, 32);
    let sectors = disk_bytes / SECTOR;
    let (first, last) = (u64_at(&primary, 40), u64_at(&primary, 48));
    let table_end = (entries.len() as u64)
        .div_ceil(SECTOR)
        .checked_add(u64_at(&primary, 72));
    if backup_lba >= sectors
        || first > last
        || last >= backup_lba
        || u64_at(&primary, 72) < 2
        || table_end.is_none_or(|end| end > first)
    {
        return Err(invalid("the partition table is not laid out as one"));
    }
    let (backup, copy) = checked_table(disk, backup_lba)?;
    if entries != copy
        || u64_at(&backup, 32) != 1
        || primary[8..16] != backup[8..16]
        || primary[40..72] != backup[40..72]
        || primary[80..92] != backup[80..92]
    {
        return Err(invalid("the partition table and its copy differ"));
    }
    let found = partitions(disk)?;
    // Where each may be, and that none is twice there.
    let mut order: Vec<&Partition> = found.iter().collect();
    order.sort_by_key(|p| p.start);
    let end = |p: &Partition| (p.start / SECTOR).checked_add(p.len / SECTOR);
    if !order
        .iter()
        .all(|p| p.start / SECTOR >= first && end(p).is_some_and(|end| end <= last + 1))
    {
        return Err(invalid("a partition lies outside the disk"));
    }
    if order.windows(2).any(|p| p[0].start + p[0].len > p[1].start) {
        return Err(invalid("two partitions overlap"));
    }
    let mut names: Vec<&str> = found.iter().map(|p| p.name.as_str()).collect();
    names.sort_unstable();
    let size = u32::from_le_bytes(primary[84..88].try_into().unwrap()) as usize;
    let mut ids: Vec<&[u8]> = entries
        .chunks_exact(size)
        .filter(|entry| entry[0..16].iter().any(|&b| b != 0))
        .map(|entry| &entry[16..32])
        .collect();
    ids.sort_unstable();
    if names.windows(2).any(|n| n[0] == n[1]) || ids.windows(2).any(|n| n[0] == n[1]) {
        return Err(invalid("two partitions have one name or identity"));
    }
    Ok(found)
}

/// The header at sector `lba` of `disk` and the entries it names, both with the checksums they
/// carry.
fn checked_table(
    disk: &mut (impl Read + Seek),
    lba: u64,
) -> io::Result<([u8; SECTOR as usize], Vec<u8>)> {
    let offset = |lba: u64| {
        lba.checked_mul(SECTOR)
            .ok_or_else(|| invalid("partition table location overflows"))
    };
    let mut header = [0u8; SECTOR as usize];
    disk.seek(SeekFrom::Start(offset(lba)?))?;
    disk.read_exact(&mut header)?;
    let u32_at = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap());
    let u64_at = |at: usize| u64::from_le_bytes(header[at..at + 8].try_into().unwrap());
    let size = u32_at(12) as usize;
    if &header[0..8] != b"EFI PART" || !(92..=SECTOR as usize).contains(&size) {
        return Err(invalid("the disk has no GUID partition table"));
    }
    let mut summed = header;
    summed[16..20].fill(0);
    if crc32(&summed[..size]) != u32_at(16) || u64_at(24) != lba {
        return Err(invalid("the partition table's checksum does not hold"));
    }
    let (count, entry_size) = (u32_at(80) as usize, u32_at(84) as usize);
    if !(128..=4096).contains(&entry_size) || count > 1024 {
        return Err(invalid(
            "the partition table's entry size or count is not plausible",
        ));
    }
    let mut entries = vec![0u8; count * entry_size];
    disk.seek(SeekFrom::Start(offset(u64_at(72))?))?;
    disk.read_exact(&mut entries)?;
    if crc32(&entries) != u32_at(88) {
        return Err(invalid("the partition table's checksum does not hold"));
    }
    Ok((header, entries))
}

/// Whether `to` can take the partitions named in `names` from `from`: every one of them on
/// `from` is on `to` too, at least as large.
pub fn fits(
    from: &mut (impl Read + Seek),
    to: &mut (impl Read + Seek),
    names: &[&str],
) -> io::Result<bool> {
    let source = partitions(from)?;
    let target = partitions(to)?;
    Ok(names
        .iter()
        .all(|name| match source.iter().find(|p| p.name == *name) {
            None => true,
            Some(src) => target.iter().any(|p| p.name == *name && p.len >= src.len),
        }))
}

/// Whether nothing was ever written to the start of the partition `name`: Android formats
/// userdata on its first boot, so a blank one means Android never ran from this disk.
pub fn partition_is_blank(disk: &mut (impl Read + Seek), name: &str) -> io::Result<bool> {
    let part = partitions(disk)?
        .into_iter()
        .find(|p| p.name == name)
        .ok_or_else(|| invalid(format!("the disk has no {name} partition")))?;
    let mut start = vec![0u8; part.len.min(BLANK_PROBE as u64) as usize];
    disk.seek(SeekFrom::Start(part.start))?;
    disk.read_exact(&mut start)?;
    Ok(start.iter().all(|&b| b == 0))
}

/// Copies the partitions named in `names` from `from` to `to`, which must both have them,
/// with the destination's at least as large. Copies in whole megabytes, aligned, as raw
/// disk devices need, and zeroes what is left of a larger destination partition.
pub fn copy_partitions(
    from: &mut (impl Read + Seek),
    to: &mut (impl Read + Write + Seek),
    names: &[&str],
) -> io::Result<()> {
    let source = partitions(from)?;
    let target = partitions(to)?;
    for name in names {
        let find = |list: &[Partition], side: &str| {
            list.iter()
                .find(|p| p.name == *name)
                .cloned()
                .ok_or_else(|| invalid(format!("the {side} disk has no {name} partition")))
        };
        let src = find(&source, "source")?;
        let dst = find(&target, "destination")?;
        if dst.len < src.len {
            return Err(invalid(format!(
                "the {name} partition is {} bytes on the destination but {} on the source",
                dst.len, src.len
            )));
        }
        const CHUNK: u64 = 1 << 20;
        let mut buffer = vec![0u8; CHUNK as usize];
        let mut done = 0;
        while done < dst.len {
            let n = CHUNK.min(dst.len - done) as usize;
            if done < src.len {
                let take = n.min((src.len - done) as usize);
                from.seek(SeekFrom::Start(src.start + done))?;
                from.read_exact(&mut buffer[..take])?;
                buffer[take..n].fill(0);
            } else {
                buffer[..n].fill(0);
            }
            to.seek(SeekFrom::Start(dst.start + done))?;
            to.write_all(&buffer[..n])?;
            done += n as u64;
        }
    }
    to.flush()
}

/// CRC-32 (IEEE, reflected), the checksum of a GPT header and of its entries.
pub(crate) fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Removes every partition of `disk` not named in `names` from its partition table, the
/// primary one and the backup, and returns the names it removed. The partitions it keeps
/// stay where they are, with what they hold.
///
/// A disk made for an image that kept Android on the user's disk still has Android's
/// partitions after its image moves Android to a disk of its own. Android finds partitions
/// by name, so the stale ones would stand in for the image's.
pub fn keep_only(disk: &mut (impl Read + Write + Seek), names: &[&str]) -> io::Result<Vec<String>> {
    let mut header = [0u8; SECTOR as usize];
    disk.seek(SeekFrom::Start(SECTOR))?;
    disk.read_exact(&mut header)?;
    if &header[0..8] != b"EFI PART" {
        return Err(invalid("the disk has no GUID partition table"));
    }
    partitions(disk)?;
    let entries_lba = u64::from_le_bytes(header[72..80].try_into().unwrap());
    let count = u32::from_le_bytes(header[80..84].try_into().unwrap()) as usize;
    let entry_size = u32::from_le_bytes(header[84..88].try_into().unwrap()) as usize;
    let bytes = (count * entry_size).div_ceil(SECTOR as usize) * SECTOR as usize;
    let mut table = vec![0u8; bytes];
    disk.seek(SeekFrom::Start(entries_lba * SECTOR))?;
    disk.read_exact(&mut table)?;

    let mut dropped = Vec::new();
    for entry in table.chunks_mut(entry_size).take(count) {
        if entry[0..16].iter().all(|&b| b == 0) {
            continue;
        }
        let units: Vec<u16> = entry[56..128]
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&u| u != 0)
            .collect();
        let name = String::from_utf16_lossy(&units);
        if !names.contains(&name.as_str()) {
            entry.fill(0);
            dropped.push(name);
        }
    }
    if dropped.is_empty() {
        return Ok(dropped);
    }
    let entries_crc = crc32(&table[..count * entry_size]);

    // The primary header names where its backup is; a table without one (only ever made
    // by hand) has only the primary to change.
    let backup_lba = u64::from_le_bytes(header[32..40].try_into().unwrap());
    let mut headers = vec![(SECTOR, header)];
    if backup_lba > 1 {
        let mut backup = [0u8; SECTOR as usize];
        let at = backup_lba
            .checked_mul(SECTOR)
            .ok_or_else(|| invalid("backup partition table location overflows"))?;
        disk.seek(SeekFrom::Start(at))?;
        if disk.read_exact(&mut backup).is_ok() && &backup[0..8] == b"EFI PART" {
            headers.push((at, backup));
        }
    }
    for (at, mut header) in headers {
        let entries_at = u64::from_le_bytes(header[72..80].try_into().unwrap())
            .checked_mul(SECTOR)
            .ok_or_else(|| invalid("partition table location overflows"))?;
        disk.seek(SeekFrom::Start(entries_at))?;
        disk.write_all(&table)?;
        let size = match u32::from_le_bytes(header[12..16].try_into().unwrap()) as usize {
            0 => 92,
            n => n.min(SECTOR as usize),
        };
        header[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        header[16..20].fill(0);
        let crc = crc32(&header[..size]);
        header[16..20].copy_from_slice(&crc.to_le_bytes());
        disk.seek(SeekFrom::Start(at))?;
        disk.write_all(&header)?;
    }
    disk.flush()?;
    Ok(dropped)
}

/// The sectors a partition is sized in when it grows: 1 MiB, so a file system's blocks stay
/// aligned.
const GROWTH_ALIGN: u64 = (1 << 20) / SECTOR;

/// Fits the partition table of `disk`, now `disk_bytes` long, to that size: the backup table
/// moves to the new end, the protective MBR covers the whole disk, and the partition `name`,
/// which must be the last on the disk, grows to fill what follows it (in whole mebibytes).
/// Returns the partition's size in bytes afterwards.
///
/// A disk only grows: a partition table that already ends at the disk's end, or a disk
/// smaller than the table says, is left as it is. Nothing a partition holds moves, so the
/// file system on `name` keeps its data and grows into the space afterwards.
pub fn grow_last_partition(
    disk: &mut (impl Read + Write + Seek),
    disk_bytes: u64,
    name: &str,
) -> io::Result<u64> {
    let mut header = [0u8; SECTOR as usize];
    disk.seek(SeekFrom::Start(SECTOR))?;
    disk.read_exact(&mut header)?;
    if &header[0..8] != b"EFI PART" {
        return Err(invalid("the disk has no GUID partition table"));
    }
    let found = partitions(disk)?;
    let part = found
        .iter()
        .find(|p| p.name == name)
        .cloned()
        .ok_or_else(|| invalid(format!("the disk has no {name} partition")))?;
    if found.iter().any(|p| p.name != name && p.start > part.start) {
        return Err(invalid(format!(
            "the {name} partition is not the last on the disk, so it cannot grow"
        )));
    }
    let u64_at = |h: &[u8], at: usize| u64::from_le_bytes(h[at..at + 8].try_into().unwrap());
    let entries_lba = u64_at(&header, 72);
    let count = u32::from_le_bytes(header[80..84].try_into().unwrap()) as usize;
    let entry_size = u32::from_le_bytes(header[84..88].try_into().unwrap()) as usize;
    let entry_sectors = ((count * entry_size) as u64).div_ceil(SECTOR);
    let old_backup_lba = u64_at(&header, 32);
    let old_last_usable = u64_at(&header, 48);

    let disk_sectors = disk_bytes / SECTOR;
    let backup_lba = disk_sectors
        .checked_sub(1)
        .ok_or_else(|| invalid("the disk is empty"))?;
    let backup_entries_lba = backup_lba
        .checked_sub(entry_sectors)
        .ok_or_else(|| invalid("the disk is too small for its partition table"))?;
    let last_usable = backup_entries_lba - 1;
    let first = part.start / SECTOR;
    let old_last = first + part.len / SECTOR - 1;
    if last_usable <= old_last_usable || backup_lba <= old_backup_lba {
        // Already fitted, or the disk is not larger than the table: nothing grows.
        return Ok(part.len);
    }
    let sectors = (last_usable + 1 - first) / GROWTH_ALIGN * GROWTH_ALIGN;
    let last = (first + sectors - 1).max(old_last);

    let table_bytes = entry_sectors as usize * SECTOR as usize;
    let mut table = vec![0u8; table_bytes];
    disk.seek(SeekFrom::Start(entries_lba * SECTOR))?;
    disk.read_exact(&mut table)?;
    let mut grown = false;
    for entry in table.chunks_mut(entry_size).take(count) {
        if entry[0..16].iter().all(|&b| b == 0) {
            continue;
        }
        let units: Vec<u16> = entry[56..128]
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&u| u != 0)
            .collect();
        if String::from_utf16_lossy(&units) == name
            && u64::from_le_bytes(entry[32..40].try_into().unwrap()) == first
        {
            entry[40..48].copy_from_slice(&last.to_le_bytes());
            grown = true;
        }
    }
    if !grown {
        return Err(invalid(format!(
            "the {name} partition's entry was not found"
        )));
    }
    let entries_crc = crc32(&table[..count * entry_size]);
    let header_size = match u32::from_le_bytes(header[12..16].try_into().unwrap()) as usize {
        0 => 92,
        n => n.min(SECTOR as usize),
    };
    let seal = |mut h: [u8; SECTOR as usize]| {
        h[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        h[16..20].fill(0);
        let crc = crc32(&h[..header_size]);
        h[16..20].copy_from_slice(&crc.to_le_bytes());
        h
    };
    let mut primary = header;
    primary[32..40].copy_from_slice(&backup_lba.to_le_bytes());
    primary[48..56].copy_from_slice(&last_usable.to_le_bytes());
    let mut backup = primary;
    backup[24..32].copy_from_slice(&backup_lba.to_le_bytes());
    backup[32..40].copy_from_slice(&1u64.to_le_bytes());
    backup[72..80].copy_from_slice(&backup_entries_lba.to_le_bytes());
    let (primary, backup) = (seal(primary), seal(backup));

    // The backup first: until the primary names it, the old backup still stands for it.
    disk.seek(SeekFrom::Start(backup_entries_lba * SECTOR))?;
    disk.write_all(&table)?;
    disk.seek(SeekFrom::Start(backup_lba * SECTOR))?;
    disk.write_all(&backup)?;
    disk.seek(SeekFrom::Start(entries_lba * SECTOR))?;
    disk.write_all(&table)?;
    disk.seek(SeekFrom::Start(SECTOR))?;
    disk.write_all(&primary)?;
    // The old backup header now lies inside the grown partition, past its file system's end;
    // it is cleared, so no tool mistakes it for this disk's table.
    if old_backup_lba > 1 && old_backup_lba < backup_lba {
        disk.seek(SeekFrom::Start(old_backup_lba * SECTOR))?;
        disk.write_all(&[0u8; SECTOR as usize])?;
    }
    // The protective MBR's partition covers the whole disk, up to what 32 bits can say.
    let mut mbr = [0u8; SECTOR as usize];
    disk.seek(SeekFrom::Start(0))?;
    disk.read_exact(&mut mbr)?;
    if mbr[510..512] == [0x55, 0xAA] {
        let mut changed = false;
        for slot in 0..4 {
            let at = 446 + slot * 16;
            if mbr[at + 4] == 0xEE {
                let size = u32::try_from(disk_sectors - 1).unwrap_or(u32::MAX);
                mbr[at + 12..at + 16].copy_from_slice(&size.to_le_bytes());
                changed = true;
            }
        }
        if changed {
            disk.seek(SeekFrom::Start(0))?;
            disk.write_all(&mbr)?;
        }
    }
    disk.flush()?;
    Ok((last + 1 - first) * SECTOR)
}
