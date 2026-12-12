//! Disk space as Android sees it: the user's disk grown to the host volume, the room that
//! keeps the guest's free space to what the volume has free, how `/data` grows, when the host
//! asks the guest again, and when the disk file is compacted. Everything here is the hosts' shared policy,
//! tested on numbers and on disks held in memory or in plain files.

use std::fs::{File, OpenOptions};
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use dsa_host_core::disk::gpt::{grow_last_partition, partitions};
use dsa_host_core::disk::space::{
    after_stop, compact_decision, data_space_bootconfig, disk_room, grow_step_bytes, limit_bytes,
    plan_data_disk, room_bytes, room_changed, target_disk_bytes, volume_moved, DataDiskPlan,
    GuestSpace, HostVolume, Released, Returned, SpaceFollower, COMPACT_SLACK, DATA_DISK_OVERHEAD,
    DATA_SPACE_BOOTCONFIG_KEY, FOLLOW_STEP, GIB, GROW_BELOW, GROW_STEP_MAX, GROW_STEP_MIN,
    HOST_MARGIN, LARGEST_DATA_DISK, MIB, RELEASE_SLACK, ROOM_STEP,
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

fn guest(total: u64, free: u64, unwritten: u64) -> GuestSpace {
    GuestSpace {
        total_bytes: total,
        free_bytes: free,
        unwritten_bytes: unwritten,
        used_bytes: total.saturating_sub(free),
    }
}

/// A guest that reports using `used` bytes of its disk.
fn using(used: u64) -> GuestSpace {
    GuestSpace {
        used_bytes: used,
        ..guest(1000 * GIB, 500 * GIB, 0)
    }
}

/// What apps see free (statfs, as the guest's kernel shows it) once the guest has `in_use`
/// bytes in use under the limit it set from `space` and `room`.
fn seen_free(space: &GuestSpace, room: u64, in_use: u64) -> u64 {
    limit_bytes(space, room).saturating_sub(in_use)
}

#[test]
fn nfr9_free_space_follows_the_host_volume_within_a_gigabyte() {
    // /data's ext4 holds 20 GiB, 12 in use; the host volume is 1 TB, the host's own files 600 GB.
    let total = 1_000_000_000_000;
    let space = guest(20 * GIB, 8 * GIB, 0);
    let host_free = total - 600 * GIB - 12 * GIB;
    let room = room_bytes(&space, host_free);
    let free = seen_free(&space, room, space.in_use_bytes());
    assert!(free <= host_free - HOST_MARGIN);
    assert!(host_free - free < GIB, "{} apart", host_free - free);
}

#[test]
fn nfr9_the_guest_never_sees_more_free_than_the_host_can_take() {
    for total in [8 * GIB, 300 * GIB, 2048 * GIB] {
        for used in [0, GIB, 7 * GIB] {
            for host_free in [0, 100 * MIB, 600 * MIB, 10 * GIB, 1500 * GIB, 4096 * GIB] {
                for unwritten in [0, 200 * MIB] {
                    let space = guest(total, total - used, unwritten);
                    let room = room_bytes(&space, host_free);
                    let seen = seen_free(&space, room, space.in_use_bytes());
                    let can_take = host_free
                        .saturating_sub(HOST_MARGIN)
                        .saturating_sub(unwritten);
                    assert_eq!(
                        seen, can_take,
                        "fs {total}, used {used}, host free {host_free}: sees {seen}, the host \
                         can take {can_take}"
                    );
                }
            }
        }
    }
}

#[test]
fn nfr9_the_room_leaves_the_host_margin_and_unwritten_data() {
    // The room is the volume's free space less the margin the host keeps for itself and less
    // what the guest wrote that is not on its disk yet, never below nothing.
    let space = guest(20 * GIB, 8 * GIB, 0);
    let pending = guest(20 * GIB, 8 * GIB, 2 * GIB);
    assert_eq!(room_bytes(&space, 50 * GIB), 50 * GIB - HOST_MARGIN);
    assert_eq!(room_bytes(&pending, 50 * GIB), 48 * GIB - HOST_MARGIN);
    assert_eq!(room_bytes(&pending, GIB), 0);
    assert_eq!(room_bytes(&space, HOST_MARGIN), 0);
    assert_eq!(room_bytes(&space, 0), 0);
}

#[test]
fn nfr9_the_room_is_anchored_at_the_reported_use() {
    // The guest reports 12 GiB in use, then writes 3 GiB before the host's room arrives. The
    // host read its volume after those writes landed, so its free space is 3 GiB smaller; the
    // guest sets its limit from the use it reported, so the 3 GiB count against it twice, and
    // it never sees more free than the volume can still take.
    let space = guest(20 * GIB, 8 * GIB, 0);
    let written = 3 * GIB;
    let host_free_then = 100 * GIB;
    let host_free_now = host_free_then - written;
    let room = room_bytes(&space, host_free_now);
    let seen = seen_free(&space, room, space.in_use_bytes() + written);
    assert!(seen <= host_free_now - HOST_MARGIN);
    assert_eq!(seen, host_free_now - HOST_MARGIN - written);
    // Writes still in memory when the host read its volume are in the report's unwritten
    // data, so they count against the room once they land.
    let pending = guest(20 * GIB, 8 * GIB, written);
    let room = room_bytes(&pending, host_free_then);
    assert!(
        seen_free(&pending, room, pending.in_use_bytes()) <= host_free_then - HOST_MARGIN - written
    );
    // The limit is the reported use plus the room, whatever the file system's size.
    assert_eq!(limit_bytes(&space, 5 * GIB), 17 * GIB);
    assert_eq!(
        limit_bytes(&guest(933 * GIB, 900 * GIB, 0), 5 * GIB),
        38 * GIB
    );
}

#[test]
fn nfr9_android_runs_low_on_storage_before_the_host_volume_is_full() {
    let space = guest(20 * GIB, 8 * GIB, 0);
    // The host has 800 MB left: the guest sees less than Android's low storage threshold.
    let host_free = 800_000_000;
    let seen = seen_free(&space, room_bytes(&space, host_free), space.in_use_bytes());
    assert!(
        seen < ANDROID_LOW_STORAGE,
        "the guest still sees {seen} free"
    );
    // With the volume full, the guest may write nothing more.
    assert_eq!(
        seen_free(&space, room_bytes(&space, 0), space.in_use_bytes()),
        0
    );
    assert_eq!(
        seen_free(
            &space,
            room_bytes(&space, HOST_MARGIN),
            space.in_use_bytes()
        ),
        0
    );
}

#[test]
fn nfr9_the_grow_step_follows_the_file_system_size() {
    // A quarter of the file system, at least 8 GiB, so a small /data grows rarely, and at
    // most 64 GiB, so one growth never waits long.
    assert_eq!(grow_step_bytes(0), GROW_STEP_MIN);
    assert_eq!(grow_step_bytes(8 * GIB), GROW_STEP_MIN);
    assert_eq!(grow_step_bytes(40 * GIB), 10 * GIB);
    assert_eq!(grow_step_bytes(100 * GIB), 25 * GIB);
    assert_eq!(grow_step_bytes(933 * GIB), GROW_STEP_MAX);
    assert_eq!(GROW_STEP_MIN, 8 * GIB);
    assert_eq!(GROW_STEP_MAX, 64 * GIB);
    assert_eq!(GROW_BELOW, 4 * GIB);
    // Whole mebibytes.
    assert_eq!(grow_step_bytes(100 * GIB + 3) % MIB, 0);
    let volume = HostVolume {
        total_bytes: 1000 * GIB,
        free_bytes: 400 * GIB,
    };
    let room = disk_room(&guest(100 * GIB, 50 * GIB, 0), &volume);
    assert_eq!(room.volume_bytes, 1000 * GIB);
    assert_eq!(room.room_bytes, 400 * GIB - HOST_MARGIN);
    assert_eq!(room.grow_below_bytes, GROW_BELOW);
    assert_eq!(room.grow_step_bytes, 25 * GIB);
}

#[test]
fn nfr9_the_bootconfig_carries_the_volume_and_room() {
    // At a start the host knows its volume but not yet /data's size, so the step is the least
    // one; the guest counts the room from what /data has in use then.
    let volume = HostVolume {
        total_bytes: 1_000_204_886_016,
        free_bytes: 300 * GIB,
    };
    assert_eq!(DATA_SPACE_BOOTCONFIG_KEY, "androidboot.dsa.data_space");
    assert_eq!(
        data_space_bootconfig(&volume),
        format!(
            "androidboot.dsa.data_space = \"1000204886016 {} {} {}\"\n",
            300 * GIB - HOST_MARGIN,
            4 * GIB,
            8 * GIB
        )
    );
    // A volume with less free than the margin gives no room at all.
    let full = HostVolume {
        total_bytes: 500 * GIB,
        free_bytes: 100 * MIB,
    };
    assert!(data_space_bootconfig(&full).contains(&format!("\"{} 0 ", 500 * GIB)));
}

#[test]
fn nfr9_the_room_follows_the_host_both_ways() {
    let volume = |free| HostVolume {
        total_bytes: 1000 * GIB,
        free_bytes: free,
    };
    let space = guest(20 * GIB, 8 * GIB, 0);
    let first = disk_room(&space, &volume(300 * GIB));
    let sent = Some((limit_bytes(&space, first.room_bytes), first));
    // The host frees 200 GB: the guest may take that much more.
    let more = disk_room(&space, &volume(500 * GIB));
    assert_eq!(more.room_bytes, first.room_bytes + 200 * GIB);
    assert!(room_changed(sent, &space, &more));
    // The host fills 1 GB: the guest may take that much less, and is told at once.
    let less = disk_room(&space, &volume(299 * GIB));
    assert!(room_changed(sent, &space, &less));
}

#[test]
fn nfr9_the_room_is_sent_when_the_limit_falls_or_rises_a_step() {
    let volume = |free| HostVolume {
        total_bytes: 1000 * GIB,
        free_bytes: free,
    };
    let space = guest(20 * GIB, 8 * GIB, 0);
    let first = disk_room(&space, &volume(100 * GIB));
    assert!(room_changed(None, &space, &first));
    let sent = Some((limit_bytes(&space, first.room_bytes), first));
    assert!(!room_changed(sent, &space, &first));
    // A rise of less than a step is not sent; a step is.
    let up = disk_room(&space, &volume(100 * GIB + ROOM_STEP - MIB));
    assert!(!room_changed(sent, &space, &up));
    let step = disk_room(&space, &volume(100 * GIB + ROOM_STEP));
    assert!(room_changed(sent, &space, &step));
    // Any fall is sent.
    let down = disk_room(&space, &volume(100 * GIB - MIB));
    assert!(room_changed(sent, &space, &down));
    // The guest wrote 1 GiB, which the host volume lost too: its limit stays, nothing is sent.
    let wrote = guest(20 * GIB, 7 * GIB, 0);
    assert!(!room_changed(
        sent,
        &wrote,
        &disk_room(&wrote, &volume(99 * GIB))
    ));
    // /data grew to a size whose step is larger: the new step is sent.
    let grown = guest(100 * GIB, 88 * GIB, 0);
    assert!(room_changed(
        sent,
        &grown,
        &disk_room(&grown, &volume(100 * GIB))
    ));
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

/// The owner's disk on 2026-12-11: every stop compacted it for ten seconds and gave nothing
/// back, since it holds inode tables the guest does not count.
#[test]
fn nfr9_a_compaction_that_can_give_nothing_more_back_is_not_made_again() {
    let guest = using(14_814 * MIB);
    let first = after_stop(48_503 * MIB, Some(&guest), &Returned::default());
    assert!(first.release && first.compact.compact);
    // Its free space could not be given back, and a compaction ran.
    let returned = Returned::default().after(48_315 * MIB, Some(&guest), false, true);
    for held in [48_315 * MIB, 48_315 * MIB + COMPACT_SLACK] {
        let next = after_stop(held, Some(&guest), &returned);
        assert!(!next.compact.compact, "{}", next.compact.why);
        assert!(
            next.compact.why.contains("33501 MiB"),
            "{}",
            next.compact.why
        );
        // The free space is looked for until it is found.
        assert!(next.release);
        // Nor when Android did not report.
        assert!(!after_stop(held, None, &returned).compact.compact);
    }
    let grown = 48_315 * MIB + COMPACT_SLACK + MIB;
    for guest in [Some(&guest), None] {
        assert!(after_stop(grown, guest, &returned).compact.compact);
    }
    // A file that grew with what Android uses is not compacted: it holds no more than that
    // which the last compaction could not give back.
    let more = using(14_814 * MIB + COMPACT_SLACK + MIB);
    assert!(!after_stop(grown, Some(&more), &returned).compact.compact);
}

#[test]
fn nfr9_free_space_is_looked_for_again_when_there_is_more_of_it() {
    // What the owner's disk comes to: 608 MiB more than Android uses, in pieces too small to
    // give back.
    let guest = using(14_915 * MIB);
    let returned = Returned::default().after(15_523 * MIB, Some(&guest), true, false);
    let next = after_stop(15_523 * MIB + RELEASE_SLACK, Some(&guest), &returned);
    assert!(!next.release && !next.compact.compact);
    // The file grew, or Android deleted something.
    let grown = 15_523 * MIB + RELEASE_SLACK + MIB;
    assert!(after_stop(grown, Some(&guest), &returned).release);
    let deleted = using(14_915 * MIB - RELEASE_SLACK - MIB);
    assert!(after_stop(15_523 * MIB, Some(&deleted), &returned).release);
    // Android using what the file grew by is nothing to give back.
    let filled = using(16_915 * MIB);
    let next = after_stop(17_523 * MIB, Some(&filled), &returned);
    assert!(!next.release && !next.compact.compact);
    // A boot without a report goes by what the file holds.
    assert!(!after_stop(15_523 * MIB, None, &returned).release);
    assert!(after_stop(grown, None, &returned).release);
}

/// A disk file that cannot be sparse (Windows 10) keeps its size when Android deletes: only a
/// compaction gives that back.
#[test]
fn nfr9_what_android_deletes_is_compacted_though_the_file_did_not_grow() {
    let returned = Returned::default().after(100 * GIB, Some(&using(98 * GIB)), false, true);
    // A game of 60 GiB is removed.
    let guest = using(38 * GIB);
    assert!(
        after_stop(100 * GIB, Some(&guest), &returned)
            .compact
            .compact
    );
    // A little is not worth it.
    let guest = using(98 * GIB - COMPACT_SLACK);
    assert!(
        !after_stop(100 * GIB, Some(&guest), &returned)
            .compact
            .compact
    );
    // One made in a boot without a report says nothing of what it could not give back.
    let returned = Returned::default().after(100 * GIB, None, false, true);
    assert!(
        after_stop(100 * GIB, Some(&using(38 * GIB)), &returned)
            .compact
            .compact
    );
}

#[test]
fn nfr9_a_stop_with_nothing_to_give_back_still_remembers_the_least() {
    // 10 GiB more than Android uses, which could not be given back.
    for released in [false, true] {
        let returned =
            Returned::default().after(40 * GIB, Some(&using(30 * GIB)), released, !released);
        // Android fills 9 of them with files, then deletes those.
        let full = using(39 * GIB);
        assert!(!after_stop(40 * GIB, Some(&full), &returned).compact.compact);
        let least = returned.after(40 * GIB, Some(&full), false, false);
        assert_eq!(least.surplus_bytes, Some(GIB));
        assert_eq!(least.released == Released::Whole, released);
        let next = after_stop(40 * GIB, Some(&using(30 * GIB)), &least);
        assert!(next.release);
        assert_eq!(next.compact.compact, !released, "{}", next.compact.why);
        // A file that became smaller by itself is measured from there without a report.
        let smaller = returned.after(21 * GIB, None, false, false);
        assert_eq!(smaller.left_bytes, Some(21 * GIB));
        assert_eq!(smaller.surplus_bytes, Some(10 * GIB));
        assert_eq!(smaller.after(30 * GIB, None, false, false), smaller);
        // Nothing is remembered before the first time.
        let none = Returned::default().after(21 * GIB, Some(&full), false, false);
        assert_eq!(none, Returned::default());
    }
}

/// A compaction would write the holes full again.
#[test]
fn nfr9_a_file_released_into_is_never_compacted_again() {
    let guest = using(15 * GIB);
    // Compacted at most once, before the first hole.
    let first = after_stop(48 * GIB, Some(&guest), &Returned::default());
    assert!(first.compact.compact && first.release);
    let begun = Returned::default().begun();
    let whole = begun.after(16 * GIB, Some(&guest), true, true);
    assert_eq!(whole.released, Released::Whole);
    for mut returned in [begun, whole, whole.begun()] {
        // However much it holds, whether or not its free space can be found, and whether or
        // not Android says what it uses.
        for held in [16 * GIB, 100 * GIB, 900 * GIB] {
            for guest in [Some(&guest), None] {
                let next = after_stop(held, guest, &returned);
                assert!(!next.compact.compact, "{}", next.compact.why);
                assert!(next.compact.why.contains("given back before"));
                returned = returned.after(held, guest, false, false);
                assert_ne!(returned.released, Released::Never);
            }
        }
        let text = returned.text("5c1-9a");
        assert_ne!(Returned::parse(&text, "5c1-9a").released, Released::Never);
    }
    // One begun and not ended is gone on with.
    assert!(after_stop(16 * GIB, Some(&guest), &begun).release);
}

#[test]
fn nfr9_what_was_given_back_is_remembered_for_that_file_alone() {
    let guest = using(14 * GIB);
    for returned in [
        Returned::default(),
        Returned::default().after(21 * GIB, Some(&guest), true, false),
        Returned::default().after(21 * GIB, None, true, false),
        Returned::default().begun(),
        Returned::default()
            .begun()
            .after(21 * GIB, Some(&guest), false, true),
        Returned::default().after(21 * GIB, Some(&guest), false, true),
        Returned::default().after(21 * GIB, None, false, true),
    ] {
        let text = returned.text("5c1-9a");
        assert_eq!(Returned::parse(&text, "5c1-9a"), returned, "{text}");
        assert_eq!(Returned::parse(&text, "5c1-9b"), Returned::default());
    }
    for text in ["", "2 5c1-9a 1 1 released", "nonsense"] {
        assert_eq!(Returned::parse(text, "5c1-9a"), Returned::default());
    }
}
