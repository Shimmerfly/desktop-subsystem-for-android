//! What the user's disk file takes on its volume, which the compaction after a stop is decided
//! by: a sparse file's allocated ranges, not its length. Checked on a real NTFS file.
#![cfg(windows)]

use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use dsa_host_core::disk::free_space::{self, test_image};
use dsa_host_core::disk::space::FOLLOW_STEP;
use dsa_host_core::disk::{
    returned_file,
    space::{Released, Returned},
};
use dsa_host_windows::disk_return::{
    check_disk, export_disk, file_bytes, held_bytes, make_sparse, release_free_space, volume,
    DiskCheck, VolumeWatch,
};
use dsa_host_windows::locked_disk::{identity, is_marked_released, LockedDisk};

const MIB: u64 = 1 << 20;

#[test]
fn nfr9_the_compaction_is_decided_by_what_a_sparse_file_holds_not_its_length() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("disk-return-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("android.vhdx");
    std::fs::write(&file, []).unwrap();
    if make_sparse(&file).is_err() {
        // A volume without sparse files (FAT): the decision then goes by the length, which is
        // what such a file holds.
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    {
        let mut open = std::fs::OpenOptions::new().write(true).open(&file).unwrap();
        // 1 MiB written at 256 MiB: the range before it is a hole that takes nothing.
        open.seek(SeekFrom::Start(256 * MIB)).unwrap();
        open.write_all(&vec![0x5a; MIB as usize]).unwrap();
    }
    assert_eq!(file_bytes(&file).unwrap(), 257 * MIB);
    let held = held_bytes(&file).unwrap();
    assert!(held >= MIB, "{held}");
    assert!(
        held < 16 * MIB,
        "a sparse file holds {held} bytes for 1 MiB written"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A folder of this test's own, and in it a sparse disk file that holds what Android deleted.
/// `None` on a volume without sparse files.
fn disk_with_free_space(test: &str) -> Option<(PathBuf, PathBuf)> {
    let dir =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("android.vhdx");
    std::fs::write(&file, []).unwrap();
    if make_sparse(&file).is_err() {
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    }
    std::fs::OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .write_all(&test_image::vhdx(&test_image::disk()))
        .unwrap();
    Some((dir, file))
}

#[test]
fn nfr9_the_free_space_of_a_real_file_leaves_the_volume_and_nothing_else_changes() {
    let Some((dir, file)) = disk_with_free_space("free") else {
        return;
    };
    let bytes = std::fs::read(&file).unwrap();
    let held = held_bytes(&file).unwrap();
    let never = std::sync::atomic::AtomicBool::new(false);
    let run = release_free_space(&file, &never, &mut || Ok(())).unwrap();
    assert!(run.finished);
    let free = test_image::free_bytes();
    assert_eq!(run.held_bytes, free);
    let after = held_bytes(&file).unwrap();
    assert!(after + free <= held + MIB, "{held} bytes became {after}");
    // As many units became zeros as were free, and every other one is what it was.
    let now = std::fs::read(&file).unwrap();
    assert_eq!(now.len(), bytes.len());
    let unit = free_space::UNIT as usize;
    let mut released = 0;
    for (now, was) in now.chunks(unit).zip(bytes.chunks(unit)) {
        if now != was {
            assert!(now.iter().all(|&b| b == 0));
            released += unit as u64;
        }
    }
    assert_eq!(released, free);
    // What is a hole is not released again.
    let again = release_free_space(&file, &never, &mut || Ok(())).unwrap();
    assert_eq!((again.free_bytes, again.held_bytes), (free, 0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nfr9_a_disk_file_somebody_has_open_is_left_alone() {
    let Some((dir, file)) = disk_with_free_space("free-open") else {
        return;
    };
    let held = held_bytes(&file).unwrap();
    let never = std::sync::atomic::AtomicBool::new(false);
    let reader = std::fs::File::open(&file).unwrap();
    assert!(release_free_space(&file, &never, &mut || Ok(())).is_err());
    drop(reader);
    // Nor does a run change one once Android is starting.
    let stop = std::sync::atomic::AtomicBool::new(true);
    assert!(release_free_space(&file, &stop, &mut || Ok(())).is_err());
    assert_eq!(held_bytes(&file).unwrap(), held);
    // While a run has it, nobody else opens it.
    let locked = LockedDisk::open_to_change(&file).unwrap();
    assert!(std::fs::File::open(&file).is_err());
    drop(locked);
    // Looking at it lets others read, and not write.
    let locked = LockedDisk::open_to_read(&file).unwrap();
    assert!(std::fs::OpenOptions::new().write(true).open(&file).is_err());
    drop(locked);
    // One that is not sparse is left alone.
    let dense = dir.join("dense.vhdx");
    std::fs::write(&dense, test_image::vhdx(&test_image::disk())).unwrap();
    assert!(release_free_space(&dense, &never, &mut || Ok(()))
        .unwrap_err()
        .contains("sparse"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nfr9_a_disk_is_looked_at_without_changing_it_and_then_released() {
    let Some((dir, file)) = disk_with_free_space("free-check") else {
        return;
    };
    let held = held_bytes(&file).unwrap();
    assert!(!is_marked_released(&file).unwrap());
    let mut said = Vec::new();
    check_disk(&file, DiskCheck::Look, &mut |line| {
        said.push(line.to_string())
    })
    .unwrap();
    assert_eq!(held_bytes(&file).unwrap(), held);
    assert!(!returned_file(&file).exists());
    let expected = (held - test_image::free_bytes()) >> 20;
    let line = format!("expected after giving that back: {expected} MiB");
    assert!(said.contains(&line), "{said:?}");
    // They are not called proof that what is free is.
    assert!(said.last().unwrap().contains("not that the proof is right"));
    let digests = said[said.len() - 3..said.len() - 1].to_vec();
    assert!(
        digests.iter().all(|l| l.starts_with("in use ")),
        "{digests:?}"
    );
    said.clear();
    check_disk(&file, DiskCheck::Release, &mut |line| {
        said.push(line.to_string())
    })
    .unwrap();
    // What is in use reads the same before and after, in the file and on the disk.
    for digest in &digests {
        assert_eq!(said.iter().filter(|line| *line == digest).count(), 2);
    }
    assert!(held_bytes(&file).unwrap() < held);
    // Remembered for this file, as a stop remembers it.
    let text = std::fs::read_to_string(returned_file(&file)).unwrap();
    let id = identity(&file).unwrap();
    let returned = Returned::parse(&text, &id);
    assert_eq!(returned.released, Released::Whole);
    // So it is not compacted any more, a copy of one or not.
    let why = check_disk(&file, DiskCheck::Compact, &mut |_| {}).unwrap_err();
    assert!(why.contains("not compacted"), "{why}");
    assert_eq!(returned.left_bytes, Some(held_bytes(&file).unwrap()));
    // A copy brought back in its place is another file.
    let copy = dir.join("copy.vhdx");
    std::fs::copy(&file, &copy).unwrap();
    std::fs::rename(&copy, &file).unwrap();
    assert_ne!(identity(&file).unwrap(), id);
    // It says itself that it was released into, though nothing remembers it.
    assert!(is_marked_released(&file).unwrap());
    std::fs::remove_file(returned_file(&file)).unwrap();
    let why = check_disk(&file, DiskCheck::Compact, &mut |_| {}).unwrap_err();
    assert!(why.contains("not compacted"), "{why}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nfr9_a_disk_in_use_is_not_looked_at_and_says_so() {
    let Some((dir, file)) = disk_with_free_space("free-in-use") else {
        return;
    };
    // As a running Android has it.
    let running = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&file)
        .unwrap();
    for check in [DiskCheck::Look, DiskCheck::Release, DiskCheck::Compact] {
        let why = check_disk(&file, check, &mut |line| panic!("said {line}")).unwrap_err();
        assert!(why.contains("Android is running"), "{why}");
    }
    drop(running);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nfr9_a_users_own_disk_is_not_compacted_to_measure_it() {
    let Some((dir, made)) = disk_with_free_space("free-compact") else {
        return;
    };
    let file = dir.join("copy.vhdx");
    std::fs::rename(&made, &file).unwrap();
    // A user's own disk: by the records a start keeps beside it, and by where it is.
    let before = std::fs::read(&file).unwrap();
    let refused = |disk: &std::path::Path| {
        let why = check_disk(disk, DiskCheck::Compact, &mut |_| {}).unwrap_err();
        assert!(why.contains("only a copy"), "{why}");
    };
    for record in ["image-version", "fitted-size"] {
        let record = file.with_extension(record);
        std::fs::write(&record, "1").unwrap();
        refused(&file);
        std::fs::remove_file(&record).unwrap();
    }
    let home = dir.join("DSA");
    std::fs::create_dir(&home).unwrap();
    let theirs = home.join("android.vhdx");
    std::fs::rename(&file, &theirs).unwrap();
    refused(&theirs);
    assert!(std::fs::read(&theirs).unwrap() == before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nfr9_data_of_a_copy_is_written_for_other_programs_to_read() {
    let Some((dir, file)) = disk_with_free_space("free-export") else {
        return;
    };
    let bytes = std::fs::read(&file).unwrap();
    let disk = test_image::disk();
    let data = &disk[test_image::DATA_AT..38 * MIB as usize];
    let (before, after) = (dir.join("before.img"), dir.join("after.img"));
    export_disk(&file, &before, &mut |_| {}).unwrap();
    assert!(std::fs::read(&before).unwrap() == data);
    assert!(std::fs::read(&file).unwrap() == bytes);
    // Nothing that is there is written over.
    assert!(export_disk(&file, &before, &mut |_| {}).is_err());
    assert!(std::fs::read(&before).unwrap() == data);
    let never = std::sync::atomic::AtomicBool::new(false);
    release_free_space(&file, &never, &mut || Ok(())).unwrap();
    export_disk(&file, &after, &mut |_| {}).unwrap();
    assert!(held_bytes(&after).unwrap() < held_bytes(&before).unwrap());
    // Not of a disk that cannot be read, which leaves no file, nor beside a user's.
    let other = dir.join("other.img");
    let nothing = dir.join("nothing.vhdx");
    std::fs::write(&nothing, b"nothing").unwrap();
    assert!(export_disk(&nothing, &other, &mut |_| {}).is_err());
    assert!(!other.exists());
    let home = dir.join("DSA");
    std::fs::create_dir(&home).unwrap();
    let theirs = home.join("other.img");
    let why = export_disk(&file, &theirs, &mut |_| {}).unwrap_err();
    assert!(why.contains("user's Android") && !theirs.exists(), "{why}");
    std::fs::rename(&file, home.join("android.vhdx")).unwrap();
    let why = export_disk(&home.join("android.vhdx"), &other, &mut |_| {}).unwrap_err();
    assert!(why.contains("only a copy") && !other.exists(), "{why}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nfr9_the_pieces_of_a_real_file_are_counted() {
    use free_space::DiskFile;
    let Some((dir, file)) = disk_with_free_space("free-pieces") else {
        return;
    };
    let never = std::sync::atomic::AtomicBool::new(false);
    let run = release_free_space(&file, &never, &mut || Ok(())).unwrap();
    // Each hole is a piece, with one after it.
    let count = LockedDisk::open_to_read(&file).unwrap().pieces().unwrap();
    assert!(run.pieces.0 >= 1 && run.pieces.1 == count);
    assert!((10..1000).contains(&count), "{count}");
    // Made whole again, and released again, it is not in more and more.
    for _ in 0..3 {
        std::fs::OpenOptions::new()
            .write(true)
            .open(&file)
            .unwrap()
            .write_all(&test_image::vhdx(&test_image::disk()))
            .unwrap();
        let again = release_free_space(&file, &never, &mut || Ok(())).unwrap();
        assert!(
            again.pieces.1 < 4 * count,
            "{:?} after {count}",
            again.pieces
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nfr9_no_hole_is_made_when_that_cannot_be_remembered() {
    let Some((dir, file)) = disk_with_free_space("free-remember") else {
        return;
    };
    let held = held_bytes(&file).unwrap();
    let never = std::sync::atomic::AtomicBool::new(false);
    let why = release_free_space(&file, &never, &mut || Err("no room".into())).unwrap_err();
    assert!(why.contains("no room"));
    assert_eq!(held_bytes(&file).unwrap(), held);
    // Nor when what is remembered has no place to be.
    std::fs::create_dir(returned_file(&file)).unwrap();
    assert!(check_disk(&file, DiskCheck::Release, &mut |_| {}).is_err());
    assert_eq!(held_bytes(&file).unwrap(), held);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nfr9_a_disk_file_is_read_at_any_offset() {
    use free_space::DiskFile;
    let Some((dir, file)) = disk_with_free_space("free-read") else {
        return;
    };
    let bytes = std::fs::read(&file).unwrap();
    let mut disk = LockedDisk::open_to_read(&file).unwrap();
    let end = bytes.len();
    for (at, len) in [
        (0, 8),
        (4095, 2),
        (5 * 1024 * 1024 - 7, (2 << 20) + 13),
        (end - 100, 100),
    ] {
        let mut read = vec![0u8; len];
        disk.read_at(at as u64, &mut read).unwrap();
        assert!(read == bytes[at..at + len], "{len} bytes at {at}");
    }
    assert!(disk.read_at(end as u64 - 4, &mut [0; 8]).is_err());
    drop(disk);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The volume watch tests measure the free space of one volume, which the 320 MiB file each of
/// them makes moves by more than a step. Run side by side, each would see the other's file, so
/// they take turns.
static VOLUME: Mutex<()> = Mutex::new(());

fn volume_to_this_test() -> MutexGuard<'static, ()> {
    VOLUME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Makes `path` a file NTFS allocates in full (not sparse), of 320 MiB: more than the step the
/// session follows.
fn take_a_step(path: &std::path::Path) {
    let file = std::fs::File::create(path).unwrap();
    file.set_len(320 * MIB).unwrap();
    file.sync_all().unwrap();
}

#[test]
fn nfr9_the_volume_watch_wakes_the_session_only_when_the_free_space_moved_by_a_step() {
    // A build on the same drive changes many small files: the watch's thread wakes for them,
    // reads the free space once for each buffer of changes, and tells the session nothing,
    // since the free space moved by less than a step. A file that takes more than a step then
    // tells the session. Each time the session is told, the free space has moved by a step
    // since the watch started.
    let _volume = volume_to_this_test();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("volume-watch-small-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let disk = dir.join("android.vhdx");
    std::fs::write(&disk, []).unwrap();
    let (told, heard) = std::sync::mpsc::channel::<()>();
    let told = Mutex::new(told);
    let free_when_told = Arc::new(Mutex::new(Vec::new()));
    let watch = {
        let free_when_told = Arc::clone(&free_when_told);
        let watched = disk.clone();
        VolumeWatch::start(
            &disk,
            Arc::new(move || {
                let free = volume(&watched).unwrap().free_bytes;
                free_when_told.lock().unwrap().push(free);
                let _ = told.lock().unwrap().send(());
            }),
        )
        .unwrap()
    };
    let at_start = volume(&disk).unwrap().free_bytes;
    for i in 0..500 {
        let small = dir.join(format!("small-{i}.o"));
        std::fs::write(&small, vec![1u8; 4096]).unwrap();
        std::fs::remove_file(&small).unwrap();
    }
    take_a_step(&dir.join("host-file.bin"));
    heard
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the watch told the session of the file that took a step");
    // Dropping the watch joins its thread: every call it made is in the list.
    drop(watch);
    let free_when_told = free_when_told.lock().unwrap().clone();
    assert!(
        free_when_told
            .iter()
            .all(|&free| at_start.abs_diff(free) >= FOLLOW_STEP),
        "the watch woke the session for changes that moved less than a step: free space \
         {at_start} at the start, {free_when_told:?} when told"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nfr9_the_volume_watch_calls_back_when_a_host_file_takes_room_and_stops_when_dropped() {
    // The OS's notification of a change to the volume's files, not a look on a timer: a file
    // that takes 320 MiB (more than the step the session follows) moves the free space, and
    // the watch tells the session.
    let _volume = volume_to_this_test();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("volume-watch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let disk = dir.join("android.vhdx");
    std::fs::write(&disk, []).unwrap();
    let (told, heard) = std::sync::mpsc::channel::<()>();
    let told = std::sync::Mutex::new(told);
    let watch = VolumeWatch::start(
        &disk,
        std::sync::Arc::new(move || {
            let _ = told.lock().unwrap().send(());
        }),
    )
    .unwrap();
    take_a_step(&dir.join("host-file.bin"));
    assert!(
        heard
            .recv_timeout(std::time::Duration::from_secs(30))
            .is_ok(),
        "the watch did not say the volume changed"
    );
    // Dropping the watch ends its thread at once.
    let dropped = std::time::Instant::now();
    drop(watch);
    assert!(dropped.elapsed() < std::time::Duration::from_secs(5));
    let _ = std::fs::remove_dir_all(&dir);
}
