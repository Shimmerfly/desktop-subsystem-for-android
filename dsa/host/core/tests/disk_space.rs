//! Disk space as Android sees it: the user's disk grown to the host volume, the reserve that
//! keeps the guest's free space to what the volume has free, when the host asks the guest
//! again, and when the disk file is compacted. Everything here is the hosts' shared policy,
//! tested on numbers and on disks held in memory or in plain files.

use std::fs::{File, OpenOptions};
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use dsa_host_core::disk::gpt::{grow_last_partition, partitions};
use dsa_host_core::disk::space::{
    compact_decision, plan_data_disk, reserve_bytes, reserve_changed, target_disk_bytes,
    volume_moved, DataDiskPlan, GuestSpace, SpaceFollower, COMPACT_SLACK, DATA_DISK_OVERHEAD,
    FOLLOW_STEP, GIB, HOST_MARGIN, LARGEST_DATA_DISK, MIB, RESERVE_STEP,
};
use dsa_host_core::disk::{fit_data_disk, fitted_sizes, DiskBackend, DATA_PARTITION};

const SECTOR: u64 = 512;

/// Android's own threshold for low storage on a large disk (`StorageManager`, 500 MB): below it
/// Android tells the user and clears caches.
const ANDROID_LOW_STORAGE: u64 = 500_000_000;

/// The protective MBR, both partition tables and their entries, as `sgdisk` writes a disk of
/// `disk_bytes` with `parts` (name, bytes) from 1 MiB on, one after another.
fn gpt_disk(disk_bytes: u64, parts: &[(&str, u64)]) -> Vec<u8> {
    let mut disk = vec![0u8; disk_bytes as usize];
    let sectors = disk_bytes / SECTOR;
    // Protective MBR.
    disk[446 + 4] = 0xEE;
    disk[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
    disk[446 + 12..446 + 16].copy_from_slice(&((sectors - 1) as u32).to_le_bytes());
    disk[510] = 0x55;
    disk[511] = 0xAA;
    let mut table = vec![0u8; 128 * 128];
    let mut at = MIB;
    for (i, (name, len)) in parts.iter().enumerate() {
        let entry = &mut table[i * 128..(i + 1) * 128];
        entry[0..16].copy_from_slice(&[0xAF; 16]);
        entry[16..32].copy_from_slice(&[i as u8 + 1; 16]);
        let len = if *len == 0 {
            (sectors - 34) * SECTOR - at
        } else {
            *len
        };
        entry[32..40].copy_from_slice(&(at / SECTOR).to_le_bytes());
        entry[40..48].copy_from_slice(&((at + len) / SECTOR - 1).to_le_bytes());
        for (j, unit) in name.encode_utf16().enumerate() {
            entry[56 + j * 2..58 + j * 2].copy_from_slice(&unit.to_le_bytes());
        }
        at += len;
    }
    let entries_crc = crc32(&table);
    let header = |mine: u64, other: u64, entries: u64| {
        let mut h = [0u8; 512];
        h[0..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[24..32].copy_from_slice(&mine.to_le_bytes());
        h[32..40].copy_from_slice(&other.to_le_bytes());
        h[40..48].copy_from_slice(&34u64.to_le_bytes());
        h[48..56].copy_from_slice(&(sectors - 34).to_le_bytes());
        h[72..80].copy_from_slice(&entries.to_le_bytes());
        h[80..84].copy_from_slice(&128u32.to_le_bytes());
        h[84..88].copy_from_slice(&128u32.to_le_bytes());
        h[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        let crc = crc32(&h[..92]);
        h[16..20].copy_from_slice(&crc.to_le_bytes());
        h
    };
    let primary = header(1, sectors - 1, 2);
    let backup = header(sectors - 1, 1, sectors - 33);
    disk[512..1024].copy_from_slice(&primary);
    disk[1024..1024 + table.len()].copy_from_slice(&table);
    let backup_entries = ((sectors - 33) * SECTOR) as usize;
    disk[backup_entries..backup_entries + table.len()].copy_from_slice(&table);
    let end = disk.len();
    disk[end - 512..].copy_from_slice(&backup);
    disk
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= u32::from(b);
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

/// The user's data disk as the image makes it: misc, metadata and userdata to the end.
fn data_disk(disk_bytes: u64) -> Vec<u8> {
    gpt_disk(
        disk_bytes,
        &[("misc", MIB), ("metadata", 64 * MIB), ("userdata", 0)],
    )
}

/// Whether the header at `lba` is a valid GPT header whose entries' checksum matches.
fn header_is_valid(disk: &mut (impl Read + Seek), lba: u64) -> bool {
    let mut h = [0u8; 512];
    disk.seek(SeekFrom::Start(lba * SECTOR)).unwrap();
    disk.read_exact(&mut h).unwrap();
    if &h[0..8] != b"EFI PART" {
        return false;
    }
    let stored = u32::from_le_bytes(h[16..20].try_into().unwrap());
    let mut copy = h;
    copy[16..20].fill(0);
    if crc32(&copy[..92]) != stored {
        return false;
    }
    let entries = u64::from_le_bytes(h[72..80].try_into().unwrap());
    let mut table = vec![0u8; 128 * 128];
    disk.seek(SeekFrom::Start(entries * SECTOR)).unwrap();
    disk.read_exact(&mut table).unwrap();
    crc32(&table) == u32::from_le_bytes(h[88..92].try_into().unwrap())
}

fn userdata(disk: &mut (impl Read + Seek)) -> (u64, u64) {
    let found = partitions(disk).unwrap();
    let part = found.iter().find(|p| p.name == "userdata").unwrap();
    (part.start, part.len)
}

#[test]
fn nfr9_an_old_64_gib_disk_grows_to_the_host_volume() {
    let volume = 1_000_204_886_016; // a "1 TB" drive
    let plan = plan_data_disk(64 * GIB, None, volume);
    assert_eq!(
        plan,
        DataDiskPlan {
            grow_to: Some(target_disk_bytes(volume)),
            fit_partitions: true,
        }
    );
    let target = target_disk_bytes(volume);
    assert_eq!(target % MIB, 0);
    assert!(target >= volume + DATA_DISK_OVERHEAD);
    assert!(target < volume + DATA_DISK_OVERHEAD + MIB);
}

#[test]
fn nfr9_a_disk_never_shrinks() {
    // A 64 GiB disk on a 50 GB volume keeps its size: shrinking would cut into the data.
    let plan = plan_data_disk(64 * GIB, Some(64 * GIB), 50_000_000_000);
    assert_eq!(
        plan,
        DataDiskPlan {
            grow_to: None,
            fit_partitions: false,
        }
    );
}

#[test]
fn nfr9_a_fitted_disk_on_the_same_volume_is_left_alone() {
    let volume = 512 * GIB;
    let target = target_disk_bytes(volume);
    let plan = plan_data_disk(target, Some(target), volume);
    assert_eq!(plan.grow_to, None);
    assert!(!plan.fit_partitions);
}

#[test]
fn nfr9_a_growth_whose_table_was_not_fitted_is_fitted_at_the_next_start() {
    let volume = 512 * GIB;
    let target = target_disk_bytes(volume);
    let plan = plan_data_disk(target, Some(64 * GIB), volume);
    assert_eq!(plan.grow_to, None);
    assert!(plan.fit_partitions);
}

#[test]
fn nfr9_a_disk_grows_again_when_its_volume_grows() {
    let small = target_disk_bytes(256 * GIB);
    let plan = plan_data_disk(small, Some(small), 2048 * GIB);
    assert_eq!(plan.grow_to, Some(target_disk_bytes(2048 * GIB)));
    assert!(plan.fit_partitions);
}

#[test]
fn nfr9_the_disk_stops_at_what_ext4_without_64_bit_can_hold() {
    let plan = plan_data_disk(64 * GIB, None, 20 << 40);
    assert_eq!(plan.grow_to, Some(LARGEST_DATA_DISK));
    const { assert!(LARGEST_DATA_DISK <= 16 << 40) };
}

#[test]
fn nfr9_userdata_grows_to_the_volume_and_keeps_the_users_data() {
    let volume = 200 * MIB;
    let old = 100 * MIB;
    let mut bytes = data_disk(old);
    let (start, len) = userdata(&mut Cursor::new(&bytes));
    // Android's files in userdata and the metadata partition.
    bytes[(start + MIB) as usize..(start + 2 * MIB) as usize].fill(0x5A);
    bytes[(2 * MIB) as usize..(3 * MIB) as usize].fill(0x3C);
    let before = bytes.clone();
    let target = target_disk_bytes(volume);
    bytes.resize(target as usize, 0);
    let mut disk = Cursor::new(bytes);
    let grown = grow_last_partition(&mut disk, target, "userdata").unwrap();
    let (new_start, new_len) = userdata(&mut disk);
    assert_eq!(new_start, start, "userdata must not move");
    assert_eq!(new_len, grown);
    assert!(new_len > len);
    // /data is as large as the volume, give or take a mebibyte.
    assert!(new_len >= volume, "{new_len} < {volume}");
    assert!(new_len < volume + 4 * MIB);
    assert_eq!(new_len % MIB, 0);
    let bytes = disk.get_ref();
    let sectors = target / SECTOR;
    // Both tables are whole and the backup is at the new end.
    assert!(header_is_valid(&mut Cursor::new(bytes), 1));
    assert!(header_is_valid(&mut Cursor::new(bytes), sectors - 1));
    let backup_lba = u64::from_le_bytes(bytes[512 + 32..512 + 40].try_into().unwrap());
    assert_eq!(backup_lba, sectors - 1);
    // The partition ends before the backup entries.
    assert!((new_start + new_len) / SECTOR <= sectors - 34);
    // The protective MBR covers the grown disk.
    let mbr_size = u32::from_le_bytes(bytes[446 + 12..446 + 16].try_into().unwrap());
    assert_eq!(u64::from(mbr_size), sectors - 1);
    // Nothing the partitions hold moved.
    let data = (start + MIB) as usize..(start + 2 * MIB) as usize;
    assert_eq!(bytes[data.clone()], before[data]);
    let metadata = (2 * MIB) as usize..(3 * MIB) as usize;
    assert_eq!(bytes[metadata.clone()], before[metadata]);
    // The old backup header, inside the grown partition now, is gone.
    let old_backup = (old - SECTOR) as usize;
    assert!(bytes[old_backup..old_backup + 8] != *b"EFI PART");
}

#[test]
fn nfr9_fitting_a_fitted_disk_again_changes_nothing() {
    let target = target_disk_bytes(150 * MIB);
    let mut bytes = data_disk(80 * MIB);
    bytes.resize(target as usize, 0);
    let mut disk = Cursor::new(bytes);
    let first = grow_last_partition(&mut disk, target, "userdata").unwrap();
    let after_first = disk.get_ref().clone();
    let second = grow_last_partition(&mut disk, target, "userdata").unwrap();
    assert_eq!(first, second);
    assert_eq!(*disk.get_ref(), after_first);
}

#[test]
fn nfr9_a_partition_that_is_not_last_does_not_grow() {
    let mut bytes = gpt_disk(
        40 * MIB,
        &[("misc", MIB), ("userdata", 8 * MIB), ("metadata", 0)],
    );
    let before = bytes.clone();
    bytes.resize((80 * MIB) as usize, 0);
    let mut disk = Cursor::new(bytes);
    assert!(grow_last_partition(&mut disk, 80 * MIB, "userdata").is_err());
    assert_eq!(disk.get_ref()[..before.len()], before[..]);
}

/// Disks that are plain files.
struct Files;

impl DiskBackend for Files {
    type Device = File;

    fn open(&self, disk: &Path, write: bool) -> Result<File, String> {
        OpenOptions::new()
            .read(true)
            .write(write)
            .open(disk)
            .map_err(|e| e.to_string())
    }

    fn create(&self, _disk: &Path, _template: Option<&Path>, _size_gb: u32) -> Result<(), String> {
        Err("not used".into())
    }

    fn write_beside(&self, path: &Path, bytes: &[u8]) -> Result<(), String> {
        std::fs::write(path, bytes).map_err(|e| e.to_string())
    }
}

fn folder(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("disk-space")
        .join(format!("{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn nfr9_a_fitted_disk_records_its_sizes_beside_it() {
    let dir = folder("record");
    let disk = dir.join("android.vhdx");
    let target = target_disk_bytes(120 * MIB);
    let mut bytes = data_disk(90 * MIB);
    bytes.resize(target as usize, 0);
    std::fs::write(&disk, bytes).unwrap();
    assert_eq!(fitted_sizes(&disk), None);
    let partition = fit_data_disk(&Files, &disk, target).unwrap();
    assert_eq!(fitted_sizes(&disk), Some((target, partition)));
    assert_eq!(userdata(&mut File::open(&disk).unwrap()).1, partition);
    assert_eq!(DATA_PARTITION, "userdata");
    // The next start finds nothing to do.
    let plan = plan_data_disk(target, fitted_sizes(&disk).map(|(d, _)| d), 120 * MIB);
    assert_eq!(plan.grow_to, None);
    assert!(!plan.fit_partitions);
}

fn guest(total: u64, free: u64, reserve: u64, unwritten: u64) -> GuestSpace {
    GuestSpace {
        total_bytes: total,
        free_bytes: free,
        reserve_bytes: reserve,
        unwritten_bytes: unwritten,
        used_bytes: total.saturating_sub(free).saturating_sub(reserve),
    }
}

/// A guest that reports using `used` bytes of its disk.
fn using(used: u64) -> GuestSpace {
    GuestSpace {
        used_bytes: used,
        ..guest(1000 * GIB, 500 * GIB, 0, 0)
    }
}

/// What apps see free once the guest holds `reserve`.
fn seen_free(space: &GuestSpace, reserve: u64) -> u64 {
    (space.free_bytes + space.reserve_bytes).saturating_sub(reserve)
}

#[test]
fn nfr9_free_space_follows_the_host_volume_within_a_gigabyte() {
    // /data is as large as a 1 TB volume; the guest uses 12 GB, the host's own files 600 GB.
    let total = 1_000_000_000_000;
    let space = guest(total, total - 12 * GIB, 0, 0);
    let host_free = total - 600 * GIB - 12 * GIB;
    let reserve = reserve_bytes(&space, host_free);
    let free = seen_free(&space, reserve);
    assert!(free <= host_free - HOST_MARGIN);
    assert!(host_free - free < GIB, "{} apart", host_free - free);
}

#[test]
fn nfr9_the_guest_never_sees_more_free_than_the_host_can_take() {
    let total = 2048 * GIB;
    for used in [0, GIB, 300 * GIB, 1900 * GIB] {
        for reserve in [0, 64 * MIB, 100 * GIB] {
            for host_free in [0, 100 * MIB, 600 * MIB, 10 * GIB, 1500 * GIB, 4096 * GIB] {
                for unwritten in [0, 200 * MIB] {
                    let free = (total - used).saturating_sub(reserve);
                    let space = guest(total, free, reserve.min(total - used), unwritten);
                    let wanted = reserve_bytes(&space, host_free);
                    let seen = seen_free(&space, wanted);
                    let room = host_free
                        .saturating_sub(HOST_MARGIN)
                        .saturating_sub(unwritten);
                    assert!(
                        seen <= room,
                        "used {used}, reserve {reserve}, host free {host_free}: sees {seen}, \
                         the host can take {room}"
                    );
                    // And no more than a step below it, while /data has that much free.
                    let guest_room = space.free_bytes + space.reserve_bytes;
                    assert!(seen + RESERVE_STEP > room.min(guest_room));
                    assert!(wanted % RESERVE_STEP == 0 || wanted == guest_room);
                }
            }
        }
    }
}

#[test]
fn nfr9_data_not_yet_on_disk_counts_against_the_host() {
    let space = guest(1000 * GIB, 900 * GIB, 0, 0);
    let pending = guest(1000 * GIB, 900 * GIB, 0, 2 * GIB);
    let host_free = 50 * GIB;
    assert!(reserve_bytes(&pending, host_free) >= reserve_bytes(&space, host_free) + 2 * GIB);
}

#[test]
fn nfr9_android_runs_low_on_storage_before_the_host_volume_is_full() {
    let total = 500 * GIB;
    let space = guest(total, 400 * GIB, 0, 0);
    // The host has 800 MB left: the guest sees less than Android's low storage threshold.
    let host_free = 800_000_000;
    let seen = seen_free(&space, reserve_bytes(&space, host_free));
    assert!(
        seen < ANDROID_LOW_STORAGE,
        "the guest still sees {seen} free"
    );
    // With the volume full, the guest may write nothing more.
    assert_eq!(seen_free(&space, reserve_bytes(&space, 0)), 0);
    assert_eq!(seen_free(&space, reserve_bytes(&space, HOST_MARGIN)), 0);
}

#[test]
fn nfr9_the_reserve_follows_the_host_both_ways() {
    let total = 1000 * GIB;
    let space = guest(total, 900 * GIB, 0, 0);
    let held = reserve_bytes(&space, 300 * GIB);
    // The host frees 200 GB: the guest holds that much less.
    let after = guest(total, 900 * GIB - held, held, 0);
    let less = reserve_bytes(&after, 500 * GIB);
    assert!(less + 199 * GIB < held);
    assert!(reserve_changed(held, less));
}

#[test]
fn nfr9_the_reserve_is_sent_when_it_must_grow_or_has_moved_a_step() {
    assert!(reserve_changed(0, RESERVE_STEP));
    assert!(reserve_changed(10 * RESERVE_STEP, 11 * RESERVE_STEP));
    assert!(!reserve_changed(10 * RESERVE_STEP, 10 * RESERVE_STEP));
    assert!(!reserve_changed(10 * RESERVE_STEP + MIB, 10 * RESERVE_STEP));
    assert!(reserve_changed(10 * RESERVE_STEP, 9 * RESERVE_STEP));
}

#[test]
fn nfr9_a_file_much_larger_than_the_guest_uses_is_compacted() {
    // The owner's disk on 2026-12-04: 22.1 GB file, 11.9 GB used.
    assert!(compact_decision(22_104 * MIB, Some(&using(11_900 * MIB))).compact);
}

#[test]
fn nfr9_the_measured_disk_is_compacted() {
    // The owner's PC on 2026-12-06 (1.1.1-dev.76): android.vhdx 135,672 MiB long, sparse,
    // 47,962 MiB on the volume; Android uses about 14 GB (dumpsys diskstats). The decision
    // goes by what the file holds on the volume.
    let decision = compact_decision(47_962 * MIB, Some(&using(14 * GIB)));
    assert!(decision.compact, "{}", decision.why);
    assert!(decision.why.contains("47962 MiB"), "{}", decision.why);
    assert!(decision.why.contains("14336 MiB"), "{}", decision.why);
}

#[test]
fn nfr9_the_reason_says_the_use_counts_the_metadata_ext4_wrote() {
    // The owner's PC on 2026-12-09 (Development build 85): the file held 48,201 MiB and the
    // guest reported 43,815 MiB, of which about 29 GiB were inode tables an older build had
    // zeroed and the guest had not given back. Those are in the guest's count, so the file is
    // compared with it: 4,386 MiB above it is more than COMPACT_SLACK, and the file is
    // compacted. The log must not call the inode tables Android's use.
    let decision = compact_decision(48_201 * MIB, Some(&using(43_815 * MIB)));
    assert!(decision.compact, "{}", decision.why);
    assert!(!decision.why.contains("Android uses"), "{}", decision.why);
    assert!(decision.why.contains("metadata"), "{}", decision.why);
}

#[test]
fn nfr9_a_sparse_file_long_but_holding_what_the_guest_uses_is_not_compacted() {
    // Its length counts ranges that take nothing on the volume; only what it holds does.
    let decision = compact_decision(14 * GIB + 300 * MIB, Some(&using(14 * GIB)));
    assert!(!decision.compact, "{}", decision.why);
}

#[test]
fn nfr9_a_file_close_to_what_the_guest_uses_is_not_compacted() {
    let space = using(12 * GIB);
    assert!(!compact_decision(12 * GIB + COMPACT_SLACK, Some(&space)).compact);
    assert!(compact_decision(12 * GIB + COMPACT_SLACK + MIB, Some(&space)).compact);
    // The reason names both numbers either way, for the log.
    let kept = compact_decision(12 * GIB + COMPACT_SLACK, Some(&space));
    assert!(
        kept.why.contains("12800 MiB") && kept.why.contains("12288 MiB"),
        "{}",
        kept.why
    );
}

#[test]
fn nfr9_without_a_report_the_file_is_compacted() {
    let decision = compact_decision(GIB, None);
    assert!(decision.compact);
    assert!(decision.why.contains("did not say"), "{}", decision.why);
}

#[test]
fn nfr9_the_guest_is_asked_at_the_first_event_and_then_only_when_the_volume_moved() {
    let mut follow = SpaceFollower::new();
    assert!(follow.should_ask(100 * GIB));
    follow.answered(100 * GIB);
    // Events that moved the free space by less than a step, as the guest's own writes do, ask
    // nothing.
    assert!(!follow.should_ask(100 * GIB - FOLLOW_STEP + MIB));
    assert!(!follow.should_ask(100 * GIB));
    // A larger move asks.
    assert!(follow.should_ask(100 * GIB - FOLLOW_STEP));
    follow.answered(90 * GIB);
    assert!(follow.should_ask(80 * GIB));
}

#[test]
fn nfr9_one_question_is_out_at_a_time() {
    // A burst of the OS's notifications while the guest has not answered sends one question.
    let mut follow = SpaceFollower::new();
    assert!(follow.should_ask(100 * GIB));
    assert!(!follow.should_ask(10 * GIB));
    assert!(!follow.should_ask(5 * GIB));
    // The answer, or a report the guest sent by itself, lets the next event ask.
    follow.answered(5 * GIB);
    assert!(follow.should_ask(GIB));
    // A guest that connects anew is asked at once.
    follow.reset();
    assert!(follow.should_ask(GIB));
}

#[test]
fn nfr9_a_host_volume_watch_passes_on_only_moves_that_matter() {
    // The host's files change all day; the watch wakes the session only once they add up to a
    // step, either way.
    assert!(!volume_moved(100 * GIB, 100 * GIB - FOLLOW_STEP + MIB));
    assert!(volume_moved(100 * GIB, 100 * GIB - FOLLOW_STEP));
    assert!(volume_moved(100 * GIB, 100 * GIB + FOLLOW_STEP));
}
