//! What the user's disk file takes on its volume, which the compaction after a stop is decided
//! by: a sparse file's allocated ranges, not its length. Checked on a real NTFS file.
#![cfg(windows)]

use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use dsa_host_core::disk::space::FOLLOW_STEP;
use dsa_host_windows::disk_return::{file_bytes, held_bytes, make_sparse, volume, VolumeWatch};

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
