//! The zram backing disk: a disk of its own that the guest's zram writes its coldest pages to.
//!
//! The guest keeps idle processes' memory compressed in zram, and zram's store is still the
//! VM's memory. zram can write pages that stay cold on to a backing block device and read each
//! back on its next touch (writeback). The backing device used to be a file on the guest's
//! encrypted `/data`, through a loop device. ext4 gives no direct I/O to a file encrypted
//! without inline encryption, so every page written there was kept a second time in the guest's
//! page cache, as the file's: a writeback of 32 MiB shrank zram by 15 MiB.
//!
//! This disk is the guest's alone and holds no file system. The guest finds its one partition
//! by name ([`PARTITION_NAME`]), lays a dm-crypt mapping over it with a key it makes for that
//! boot and never stores, and names the mapping zram's backing device. zram reads and writes
//! the device with its own block requests, which never pass through the page cache, so what it
//! writes leaves the VM's memory.
//!
//! The host makes the disk new at every start ([`make_for_boot`]): what an earlier boot wrote
//! is gone with its key anyway, and a new disk takes no more of the host's disk than its
//! partition table until zram writes. It is as large as the most zram can write: zram0 holds at
//! most its own size before compression, which is half of the memory the guest boots with
//! ([`ZRAM_PERCENT`]), and each page it writes back takes a whole 4 KiB of the disk.
//!
//! Windows attaches it as a dynamic VHD ([`Format::DynamicVhd`]), which grows only as blocks
//! are written: Hyper-V on Windows 10 refuses a sparse file. The other hosts attach a raw
//! sparse file ([`Format::Raw`]). The disk's layout and size are the same on every host; only
//! the container differs.

use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use super::gpt::{crc32, SECTOR};
use crate::vhdx::guid_bytes;

/// The partition's name, which the guest finds it by (`/dev/block/by-name/dsa_zram_backing`).
/// Android makes a by-name link for the partitions of every disk below its boot devices, so the
/// name is DSA's own and never one of Android's.
pub const PARTITION_NAME: &str = "dsa_zram_backing";
/// The partition's UUID.
pub const PARTITION_UUID: &str = "3d6f1a9c-2b84-4e57-9c0a-7f5e2d1b8a46";
/// The disk's GUID in its partition table.
const DISK_GUID: &str = "a17c4e2b-9d05-4f38-b6e1-0c8d3f5a2e97";
/// GPT's type for Linux file system data, the generic Linux type. The partition holds no file
/// system; nothing in the guest reads the type.
const LINUX_DATA_TYPE: &str = "0fc63daf-8483-4772-8e79-3d69d8477de4";

/// The bootconfig line that has the guest name the partition zram's backing device, for a boot
/// the host attaches the disk to.
pub const BOOTCONFIG_ON: &str = "androidboot.dsa.zram_backing = \"on\"\n";

/// How large zram0 is for the memory the guest boots with, in percent: the image's mount table
/// sizes it `zramsize=50%`. Memory added later gets a second zram device, which has no backing
/// device.
pub const ZRAM_PERCENT: u64 = 50;

const MIB: u64 = 1 << 20;
/// The disk is a whole number of these: a dynamic VHD's block, which is the unit it grows by.
pub const BLOCK_BYTES: u64 = 2 * MIB;
/// The partition starts at 1 MiB, as partitioning tools align them, and ends 1 MiB before the
/// end, which leaves room for the backup partition table.
pub const PARTITION_OFFSET: u64 = MIB;
/// The smallest partition, for a VM given so little memory that zram0 is smaller.
pub const MIN_PARTITION_BYTES: u64 = 64 * MIB;

const ENTRIES: u64 = 128;
const ENTRY_BYTES: u64 = 128;
const ENTRY_SECTORS: u64 = ENTRIES * ENTRY_BYTES / SECTOR;

/// The VHD format's offsets: the footer copy at the start, the dynamic disk header after it,
/// then the block allocation table.
const FOOTER_BYTES: u64 = 512;
const DYNAMIC_HEADER_OFFSET: u64 = 512;
const DYNAMIC_HEADER_BYTES: usize = 1024;
const BAT_OFFSET: u64 = 1536;
/// A block's sector bitmap: one bit for each 512-byte sector of the 2 MiB block, padded to a
/// whole sector.
const BITMAP_BYTES: u64 = (BLOCK_BYTES / SECTOR / 8).div_ceil(SECTOR) * SECTOR;

/// How the host's hypervisor attaches the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// A dynamic VHD, which grows block by block as the guest writes (Hyper-V).
    DynamicVhd,
    /// A raw sparse file (crosvm, the Virtualization framework).
    Raw,
}

/// The partition's size for a guest that boots with `boot_memory_mb`: zram0's size, rounded
/// up to whole blocks, and at least [`MIN_PARTITION_BYTES`].
pub fn partition_bytes(boot_memory_mb: u32) -> u64 {
    let zram = u64::from(boot_memory_mb) * MIB * ZRAM_PERCENT / 100;
    zram.div_ceil(BLOCK_BYTES)
        .saturating_mul(BLOCK_BYTES)
        .max(MIN_PARTITION_BYTES)
}

/// The disk's size the guest sees: the partition, with 1 MiB before it for the partition table
/// and 1 MiB after it for the backup.
pub fn disk_bytes(boot_memory_mb: u32) -> u64 {
    partition_bytes(boot_memory_mb) + 2 * PARTITION_OFFSET
}

fn gpt_header(disk_sectors: u64, current: u64, backup: u64, entries_lba: u64, crc: u32) -> Vec<u8> {
    let mut h = vec![0u8; SECTOR as usize];
    h[0..8].copy_from_slice(b"EFI PART");
    h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    h[12..16].copy_from_slice(&92u32.to_le_bytes());
    h[24..32].copy_from_slice(&current.to_le_bytes());
    h[32..40].copy_from_slice(&backup.to_le_bytes());
    h[40..48].copy_from_slice(&(2 + ENTRY_SECTORS).to_le_bytes());
    h[48..56].copy_from_slice(&(disk_sectors - 2 - ENTRY_SECTORS).to_le_bytes());
    h[56..72].copy_from_slice(&guid_bytes(DISK_GUID));
    h[72..80].copy_from_slice(&entries_lba.to_le_bytes());
    h[80..84].copy_from_slice(&(ENTRIES as u32).to_le_bytes());
    h[84..88].copy_from_slice(&(ENTRY_BYTES as u32).to_le_bytes());
    h[88..92].copy_from_slice(&crc.to_le_bytes());
    let header_crc = crc32(&h[..92]);
    h[16..20].copy_from_slice(&header_crc.to_le_bytes());
    h
}

fn entries(disk_bytes: u64) -> Vec<u8> {
    let first = PARTITION_OFFSET / SECTOR;
    let last = (disk_bytes - PARTITION_OFFSET) / SECTOR - 1;
    let mut table = vec![0u8; (ENTRIES * ENTRY_BYTES) as usize];
    table[0..16].copy_from_slice(&guid_bytes(LINUX_DATA_TYPE));
    table[16..32].copy_from_slice(&guid_bytes(PARTITION_UUID));
    table[32..40].copy_from_slice(&first.to_le_bytes());
    table[40..48].copy_from_slice(&last.to_le_bytes());
    for (i, unit) in PARTITION_NAME.encode_utf16().enumerate() {
        table[56 + i * 2..58 + i * 2].copy_from_slice(&unit.to_le_bytes());
    }
    table
}

/// The disk's first bytes: the protective MBR, the partition table's header and its entries
/// (34 sectors).
pub fn gpt_head(disk_bytes: u64) -> Vec<u8> {
    let sectors = disk_bytes / SECTOR;
    let table = entries(disk_bytes);
    let mut head = vec![0u8; ((2 + ENTRY_SECTORS) * SECTOR) as usize];
    let mbr = &mut head[0..SECTOR as usize];
    mbr[446 + 1..446 + 4].copy_from_slice(&[0x00, 0x02, 0x00]);
    mbr[446 + 4] = 0xEE;
    mbr[446 + 5..446 + 8].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
    mbr[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
    let covered = (sectors - 1).min(u64::from(u32::MAX)) as u32;
    mbr[446 + 12..446 + 16].copy_from_slice(&covered.to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    let header = gpt_header(sectors, 1, sectors - 1, 2, crc32(&table));
    head[SECTOR as usize..2 * SECTOR as usize].copy_from_slice(&header);
    head[2 * SECTOR as usize..].copy_from_slice(&table);
    head
}

/// The disk's last bytes: the backup entries and the backup header (33 sectors).
pub fn gpt_tail(disk_bytes: u64) -> Vec<u8> {
    let sectors = disk_bytes / SECTOR;
    let table = entries(disk_bytes);
    let entries_lba = sectors - 1 - ENTRY_SECTORS;
    let mut tail = table.clone();
    tail.extend(gpt_header(
        sectors,
        sectors - 1,
        1,
        entries_lba,
        crc32(&table),
    ));
    tail
}

fn checksum(bytes: &[u8]) -> u32 {
    !bytes.iter().map(|&b| u32::from(b)).sum::<u32>()
}

/// The VHD footer of a dynamic disk of `disk_bytes`, with `unique_id` as its identifier.
fn vhd_footer(disk_bytes: u64, unique_id: [u8; 16]) -> Vec<u8> {
    let mut f = vec![0u8; FOOTER_BYTES as usize];
    f[0..8].copy_from_slice(b"conectix");
    f[8..12].copy_from_slice(&2u32.to_be_bytes());
    f[12..16].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    f[16..24].copy_from_slice(&DYNAMIC_HEADER_OFFSET.to_be_bytes());
    f[28..32].copy_from_slice(b"dsa ");
    f[32..36].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    f[36..40].copy_from_slice(b"Wi2k");
    f[40..48].copy_from_slice(&disk_bytes.to_be_bytes());
    f[48..56].copy_from_slice(&disk_bytes.to_be_bytes());
    let (cylinders, heads, spt) = super::pstore::geometry(disk_bytes / SECTOR);
    f[56..58].copy_from_slice(&cylinders.to_be_bytes());
    f[58] = heads;
    f[59] = spt;
    // Disk type 3: dynamic.
    f[60..64].copy_from_slice(&3u32.to_be_bytes());
    f[68..84].copy_from_slice(&unique_id);
    let sum = checksum(&f);
    f[64..68].copy_from_slice(&sum.to_be_bytes());
    f
}

fn dynamic_header(blocks: u32) -> Vec<u8> {
    let mut h = vec![0u8; DYNAMIC_HEADER_BYTES];
    h[0..8].copy_from_slice(b"cxsparse");
    h[8..16].copy_from_slice(&u64::MAX.to_be_bytes());
    h[16..24].copy_from_slice(&BAT_OFFSET.to_be_bytes());
    h[24..28].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    h[28..32].copy_from_slice(&blocks.to_be_bytes());
    h[32..36].copy_from_slice(&(BLOCK_BYTES as u32).to_be_bytes());
    let sum = checksum(&h);
    h[36..40].copy_from_slice(&sum.to_be_bytes());
    h
}

/// The whole file of a new dynamic VHD of `disk_bytes` (a whole number of [`BLOCK_BYTES`]):
/// the footer's copy, the dynamic disk header, the block allocation table, the first block
/// (the partition table) and the last block (the backup), and the footer. Every other block
/// reads as zeroes until the guest writes it, and only then takes room in the file.
pub fn dynamic_vhd(disk_bytes: u64, unique_id: [u8; 16]) -> Vec<u8> {
    assert!(
        disk_bytes % BLOCK_BYTES == 0 && disk_bytes >= 2 * BLOCK_BYTES,
        "a dynamic VHD here is a whole number of blocks, at least two"
    );
    let blocks = disk_bytes / BLOCK_BYTES;
    let bat_bytes = (blocks * 4).div_ceil(SECTOR) * SECTOR;
    let first_block = BAT_OFFSET + bat_bytes;
    let last_block = first_block + BITMAP_BYTES + BLOCK_BYTES;
    let mut file =
        Vec::with_capacity((last_block + BITMAP_BYTES + BLOCK_BYTES + FOOTER_BYTES) as usize);
    let footer = vhd_footer(disk_bytes, unique_id);
    file.extend_from_slice(&footer);
    file.extend(dynamic_header(blocks as u32));
    let mut bat = vec![0xFFu8; bat_bytes as usize];
    bat[0..4].copy_from_slice(&((first_block / SECTOR) as u32).to_be_bytes());
    let last = ((blocks - 1) * 4) as usize;
    bat[last..last + 4].copy_from_slice(&((last_block / SECTOR) as u32).to_be_bytes());
    file.extend(bat);
    // Each written block: its sector bitmap, every sector present, then its 2 MiB.
    let mut block = vec![0u8; BLOCK_BYTES as usize];
    let head = gpt_head(disk_bytes);
    block[..head.len()].copy_from_slice(&head);
    let bitmap = vec![0xFFu8; BITMAP_BYTES as usize];
    file.extend_from_slice(&bitmap);
    file.extend_from_slice(&block);
    block.fill(0);
    let tail = gpt_tail(disk_bytes);
    let at = block.len() - tail.len();
    block[at..].copy_from_slice(&tail);
    file.extend_from_slice(&bitmap);
    file.extend_from_slice(&block);
    file.extend_from_slice(&footer);
    file
}

fn unique_id() -> [u8; 16] {
    let mut id = [0u8; 16];
    if getrandom::getrandom(&mut id).is_err() {
        id = guid_bytes(DISK_GUID);
    }
    id
}

fn write_raw(path: &Path, disk_bytes: u64) -> std::io::Result<()> {
    let mut file = fs::File::create(path)?;
    // Set the length first: the file stays sparse, and only the two tables take room.
    file.set_len(disk_bytes)?;
    file.write_all(&gpt_head(disk_bytes))?;
    let tail = gpt_tail(disk_bytes);
    file.seek(SeekFrom::Start(disk_bytes - tail.len() as u64))?;
    file.write_all(&tail)?;
    file.sync_all()
}

/// Makes the disk at `path` new for a boot of a guest with `boot_memory_mb`, in `format`, and
/// returns the log line that says so. Whatever was at `path` goes first: it holds an earlier
/// boot's pages, which no key opens any more. The new disk is written beside it and renamed into
/// place, so a disk cut short never takes its place.
pub fn make_for_boot(path: &Path, format: Format, boot_memory_mb: u32) -> Result<String, String> {
    let disk = disk_bytes(boot_memory_mb);
    let fresh = new_path(path);
    let written = match format {
        Format::DynamicVhd => fs::write(&fresh, dynamic_vhd(disk, unique_id())),
        Format::Raw => write_raw(&fresh, disk),
    };
    let placed = written.and_then(|()| {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        fs::rename(&fresh, path)
    });
    if let Err(e) = placed {
        let _ = fs::remove_file(&fresh);
        return Err(format!(
            "zram's backing disk {} could not be made: {e}",
            path.display()
        ));
    }
    let file = match format {
        Format::DynamicVhd => format!(
            "a dynamic VHD of {} KiB until zram writes to it",
            fs::metadata(path).map(|m| m.len() / 1024).unwrap_or(0)
        ),
        Format::Raw => "a sparse raw file".to_string(),
    };
    Ok(format!(
        "zram's backing disk {}: {} MiB for the guest's {} MiB of zram0 ({} MiB of memory at \
         boot), made new for this boot as {file}",
        path.display(),
        partition_bytes(boot_memory_mb) / MIB,
        u64::from(boot_memory_mb) * ZRAM_PERCENT / 100,
        boot_memory_mb,
    ))
}

fn new_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".new");
    path.with_file_name(name)
}
