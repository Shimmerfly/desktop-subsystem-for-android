//! The disk the guest's zram writes its coldest pages to, the same on every host.

use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::PathBuf;

use dsa_host_core::disk::gpt::{partitions, SECTOR};
use dsa_host_core::disk::zram_backing::{
    disk_bytes, dynamic_vhd, gpt_head, gpt_tail, make_for_boot, partition_bytes, Format,
    BLOCK_BYTES, BOOTCONFIG_ON, MIN_PARTITION_BYTES, PARTITION_NAME, PARTITION_OFFSET,
    ZRAM_PERCENT,
};

const MIB: u64 = 1 << 20;

fn dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn be32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn be64(bytes: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(bytes[at..at + 8].try_into().unwrap())
}

/// What a dynamic VHD reads as: the guest's view of the disk, through the block allocation
/// table, as the VHD format defines it. Blocks with no entry read as zeroes.
fn vhd_disk(file: &[u8]) -> Vec<u8> {
    let footer = &file[file.len() - 512..];
    assert_eq!(&footer[0..8], b"conectix");
    assert_eq!(&file[0..512], footer, "the footer's copy at the start");
    let size = be64(footer, 48) as usize;
    let header = &file[be64(footer, 16) as usize..][..1024];
    assert_eq!(&header[0..8], b"cxsparse");
    let bat = be64(header, 16) as usize;
    let blocks = be32(header, 28) as usize;
    let block = be32(header, 32) as usize;
    let bitmap = (block / 512 / 8).div_ceil(512) * 512;
    let mut disk = vec![0u8; size];
    for i in 0..blocks {
        let entry = be32(file, bat + i * 4);
        if entry == u32::MAX {
            continue;
        }
        let at = entry as usize * 512;
        assert!(
            file[at..at + bitmap].iter().all(|&b| b == 0xFF),
            "every sector of a written block is present"
        );
        disk[i * block..(i + 1) * block].copy_from_slice(&file[at + bitmap..at + bitmap + block]);
    }
    disk
}

fn checksum_ok(bytes: &[u8], field: usize) -> bool {
    let stored = be32(bytes, field);
    let sum: u32 = bytes
        .iter()
        .enumerate()
        .filter(|(i, _)| !(field..field + 4).contains(i))
        .map(|(_, &b)| b as u32)
        .sum();
    stored == !sum
}

#[test]
fn nfr1_the_zram_backing_disk_holds_all_that_zram0_can_write_back() {
    // zram0 is half the memory the guest boots with, and each page written back takes a whole
    // 4 KiB of the disk however well it compressed: the partition holds all of zram0.
    assert_eq!(ZRAM_PERCENT, 50);
    assert_eq!(partition_bytes(2048), 1024 * MIB);
    assert_eq!(partition_bytes(1536), 768 * MIB);
    // Rounded up to whole blocks, never down.
    assert_eq!(partition_bytes(1537), 770 * MIB);
    for memory in [512, 1000, 1536, 2047, 2048, 4096, 16384] {
        let zram = u64::from(memory) * MIB / 2;
        let partition = partition_bytes(memory);
        assert!(partition >= zram, "{memory} MiB: {partition} < {zram}");
        assert_eq!(partition % BLOCK_BYTES, 0);
        assert!(partition - zram < BLOCK_BYTES, "{memory} MiB");
        // The partition table before it and the backup after it.
        assert_eq!(disk_bytes(memory), partition + 2 * PARTITION_OFFSET);
        assert_eq!(disk_bytes(memory) % BLOCK_BYTES, 0);
    }
    // A VM given very little memory still gets a usable partition.
    assert_eq!(partition_bytes(16), MIN_PARTITION_BYTES);
}

#[test]
fn nfr1_the_guest_finds_the_zram_backing_partition_by_its_name() {
    let disk = disk_bytes(2048);
    let mut image = gpt_head(disk);
    image.resize(disk as usize, 0);
    let tail = gpt_tail(disk);
    let at = disk as usize - tail.len();
    image[at..].copy_from_slice(&tail);
    let found = partitions(&mut Cursor::new(&image)).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, PARTITION_NAME);
    assert_eq!(found[0].start, PARTITION_OFFSET);
    assert_eq!(found[0].len, partition_bytes(2048));
    // 1 MiB aligned at both ends, and the backup header in the last sector.
    assert_eq!(found[0].start % MIB, 0);
    assert_eq!((found[0].start + found[0].len) % MIB, 0);
    assert_eq!(&image[(disk - SECTOR) as usize..][..8], b"EFI PART");
    // The name is DSA's own, never a prefix of one of Android's.
    assert_eq!(PARTITION_NAME, "dsa_zram_backing");
    for android in ["misc", "super", "userdata", "metadata", "vbmeta", "boot"] {
        assert!(!PARTITION_NAME.starts_with(android));
    }
    assert_eq!(BOOTCONFIG_ON, "androidboot.dsa.zram_backing = \"on\"\n");
}

#[test]
fn nfr1_the_windows_zram_backing_disk_grows_only_as_zram_writes() {
    // A dynamic VHD: Hyper-V on Windows 10 refuses a sparse file. Only the partition table's
    // two blocks are in the file; the rest takes room as the guest writes it.
    let disk = disk_bytes(2048);
    let file = dynamic_vhd(disk, [7; 16]);
    assert!(file.len() < 5 * MIB as usize, "{} bytes", file.len());
    let footer = &file[file.len() - 512..];
    assert_eq!(be32(footer, 60), 3, "disk type: dynamic");
    assert_eq!(be64(footer, 40), disk);
    assert_eq!(be64(footer, 48), disk);
    assert_eq!(
        be64(footer, 16),
        512,
        "the dynamic header follows the footer's copy"
    );
    assert_eq!(&footer[68..84], &[7; 16]);
    assert!(checksum_ok(footer, 64));
    let header = &file[512..1536];
    assert_eq!(be64(header, 8), u64::MAX);
    assert_eq!(be32(header, 28) as u64, disk / BLOCK_BYTES);
    assert_eq!(be32(header, 32) as u64, BLOCK_BYTES);
    assert!(checksum_ok(header, 36));
    // The guest sees the same disk as the raw one.
    let seen = vhd_disk(&file);
    assert_eq!(seen.len() as u64, disk);
    let found = partitions(&mut Cursor::new(&seen)).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, PARTITION_NAME);
    assert_eq!(found[0].len, partition_bytes(2048));
    assert!(
        seen[PARTITION_OFFSET as usize..(disk - PARTITION_OFFSET) as usize]
            .iter()
            .all(|&b| b == 0)
    );
}

#[test]
fn nfr1_each_boot_gets_a_new_zram_backing_disk() {
    // What a boot wrote is gone at the next: its key went with it, and a new disk takes no more
    // of the host's disk than its partition table.
    let folder = dir("zram-backing-each-boot");
    let path = folder.join("zram-backing.vhd");
    std::fs::write(&path, vec![0x5Au8; 3 * MIB as usize]).unwrap();
    let line = make_for_boot(&path, Format::DynamicVhd, 2048).unwrap();
    let file = std::fs::read(&path).unwrap();
    assert!(file.len() < 5 * MIB as usize);
    let seen = vhd_disk(&file);
    assert_eq!(seen.len() as u64, disk_bytes(2048));
    assert!(
        seen[PARTITION_OFFSET as usize..(disk_bytes(2048) - PARTITION_OFFSET) as usize]
            .iter()
            .all(|&b| b == 0),
        "nothing of the last boot's disk is left"
    );
    assert!(line.starts_with("zram's backing disk "), "{line}");
    assert!(
        line.contains("1024 MiB for the guest's 1024 MiB of zram0"),
        "{line}"
    );
    assert!(!folder.join("zram-backing.vhd.new").exists());

    let raw = folder.join("zram-backing.img");
    std::fs::write(&raw, b"an earlier boot's pages").unwrap();
    make_for_boot(&raw, Format::Raw, 1536).unwrap();
    let mut file = std::fs::File::open(&raw).unwrap();
    assert_eq!(file.metadata().unwrap().len(), disk_bytes(1536));
    let found = partitions(&mut file).unwrap();
    assert_eq!(found[0].name, PARTITION_NAME);
    assert_eq!(found[0].len, partition_bytes(1536));
    let mut start = vec![0u8; 64];
    file.seek(SeekFrom::Start(PARTITION_OFFSET)).unwrap();
    file.read_exact(&mut start).unwrap();
    assert!(start.iter().all(|&b| b == 0));

    // A folder that cannot hold it says so; the boot goes on without it.
    let missing = folder.join("no-such-folder").join("zram-backing.img");
    let why = make_for_boot(&missing, Format::Raw, 1536).unwrap_err();
    assert!(why.contains("could not be made"), "{why}");
}
