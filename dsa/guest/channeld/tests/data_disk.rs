//! The daemon's half of disk space that follows the host: its answers about /data, the reserve
//! it holds, and the growth of /data, on a volume held in memory. The calls on a real /data
//! are checked on Linux where the test can make a file system call of its own.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use dsa_guest_channeld::data_disk::{
    apply, report, unwritten_from_meminfo, DataDisk, DataVolume, FsStat,
};
use dsa_protocol::control::envelope::Body;
use dsa_protocol::control::{GuestDiskReserve, GuestDiskSpace, GuestDiskSpaceQuery};

const GIB: u64 = 1 << 30;
const BLOCK: u64 = 4096;

/// A /data held in memory: its size, what files take, and the reserve file.
#[derive(Default)]
struct Volume {
    total: u64,
    used: u64,
    reserve: u64,
    unwritten: u64,
    /// Set to make growing fail.
    refuse_growth: bool,
    /// Every block count /data was grown to.
    growths: Vec<u64>,
    /// Every size the reserve was set to.
    reserves: Vec<u64>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Volume>>);

impl DataVolume for Fake {
    fn stat(&mut self) -> std::io::Result<FsStat> {
        let v = self.0.lock().unwrap();
        Ok(FsStat {
            total_bytes: v.total,
            free_bytes: v.total - v.used - v.reserve,
            block_bytes: BLOCK,
        })
    }

    fn reserve_bytes(&mut self) -> std::io::Result<u64> {
        Ok(self.0.lock().unwrap().reserve)
    }

    fn set_reserve(&mut self, bytes: u64) -> std::io::Result<u64> {
        let mut v = self.0.lock().unwrap();
        v.reserves.push(bytes);
        let room = v.total - v.used;
        v.reserve = bytes.min(room);
        Ok(v.reserve)
    }

    fn grow(&mut self, blocks: u64) -> std::io::Result<()> {
        let mut v = self.0.lock().unwrap();
        if v.refuse_growth {
            return Err(std::io::Error::other("Invalid argument"));
        }
        v.growths.push(blocks);
        v.total = blocks * BLOCK;
        Ok(())
    }

    fn unwritten_bytes(&mut self) -> u64 {
        self.0.lock().unwrap().unwritten
    }
}

fn fake(total: u64, used: u64, reserve: u64) -> Fake {
    Fake(Arc::new(Mutex::new(Volume {
        total,
        used,
        reserve,
        ..Volume::default()
    })))
}

#[test]
fn nfr9_the_daemon_says_how_data_stands() {
    let mut volume = fake(1000 * GIB, 12 * GIB, 600 * GIB);
    volume.0.lock().unwrap().unwritten = 300 << 20;
    assert_eq!(
        report(&mut volume),
        GuestDiskSpace {
            total_bytes: 1000 * GIB,
            free_bytes: 388 * GIB,
            reserve_bytes: 600 * GIB,
            unwritten_bytes: 300 << 20,
            error: String::new(),
        }
    );
}

#[test]
fn nfr9_unwritten_data_is_dirty_and_writeback() {
    let meminfo = "MemTotal:        4000000 kB\nDirty:              2048 kB\n\
                   Writeback:           512 kB\nWritebackTmp:        64 kB\n";
    assert_eq!(unwritten_from_meminfo(meminfo), (2048 + 512) * 1024);
    assert_eq!(unwritten_from_meminfo(""), 0);
}

#[test]
fn nfr9_the_reserve_is_set_as_the_host_says() {
    let mut volume = fake(1000 * GIB, 12 * GIB, 0);
    let mut failed = None;
    let grew = apply(
        &mut volume,
        &GuestDiskReserve {
            reserve_bytes: 600 * GIB,
            data_partition_bytes: 1000 * GIB,
        },
        &mut failed,
        &|_| {},
    );
    assert!(!grew, "/data already fills its partition");
    let v = volume.0.lock().unwrap();
    assert_eq!(v.reserve, 600 * GIB);
    assert!(v.growths.is_empty());
}

#[test]
fn nfr9_a_reserve_larger_than_the_free_space_holds_all_of_it() {
    let mut volume = fake(100 * GIB, 90 * GIB, 0);
    apply(
        &mut volume,
        &GuestDiskReserve {
            reserve_bytes: 50 * GIB,
            data_partition_bytes: 0,
        },
        &mut None,
        &|_| {},
    );
    assert_eq!(volume.0.lock().unwrap().reserve, 10 * GIB);
}

#[test]
fn nfr9_data_grows_to_its_partition_without_showing_more_free_space() {
    // A 64 GiB /data on a disk grown to a 1000 GiB volume, 52 GiB free.
    let mut volume = fake(64 * GIB, 12 * GIB, 0);
    let free_before = volume.stat().unwrap().free_bytes;
    let mut failed = None;
    let grew = apply(
        &mut volume,
        &GuestDiskReserve {
            reserve_bytes: 0,
            data_partition_bytes: 1000 * GIB + 3 * 1024,
        },
        &mut failed,
        &|_| {},
    );
    assert!(grew);
    let stat = volume.stat().unwrap();
    // Whole blocks only, never past the partition.
    assert_eq!(stat.total_bytes, 1000 * GIB);
    assert_eq!(volume.0.lock().unwrap().growths, [1000 * GIB / BLOCK]);
    // Apps see the same free space until the host sizes the reserve for the new /data.
    assert_eq!(stat.free_bytes, free_before);
    // And at no moment more: the reserve grew before /data did.
    let reserves = volume.0.lock().unwrap().reserves.clone();
    assert_eq!(reserves.first(), Some(&(936 * GIB)));
}

#[test]
fn nfr9_data_never_shrinks() {
    let mut volume = fake(1000 * GIB, 12 * GIB, 0);
    apply(
        &mut volume,
        &GuestDiskReserve {
            reserve_bytes: 0,
            data_partition_bytes: 64 * GIB,
        },
        &mut None,
        &|_| {},
    );
    let v = volume.0.lock().unwrap();
    assert!(v.growths.is_empty());
    assert_eq!(v.total, 1000 * GIB);
}

#[test]
fn nfr9_a_growth_that_failed_is_not_tried_again_and_the_reserve_still_follows() {
    let mut volume = fake(64 * GIB, 12 * GIB, 0);
    volume.0.lock().unwrap().refuse_growth = true;
    let mut failed = None;
    let wanted = GuestDiskReserve {
        reserve_bytes: 10 * GIB,
        data_partition_bytes: 1000 * GIB,
    };
    let lines = Mutex::new(Vec::new());
    let log = |line: &str| lines.lock().unwrap().push(line.to_string());
    assert!(!apply(&mut volume, &wanted, &mut failed, &log));
    assert_eq!(failed, Some(1000 * GIB / BLOCK));
    assert_eq!(volume.0.lock().unwrap().reserve, 10 * GIB);
    assert!(lines
        .lock()
        .unwrap()
        .iter()
        .any(|l| l.contains("could not grow")));
    // The next message does not try the same growth again.
    volume.0.lock().unwrap().refuse_growth = false;
    assert!(!apply(&mut volume, &wanted, &mut failed, &|_| {}));
    assert!(volume.0.lock().unwrap().growths.is_empty());
}

fn guest_disk_space(frame: &[u8]) -> GuestDiskSpace {
    match dsa_protocol::decode(frame).unwrap().body {
        Some(Body::GuestDiskSpace(space)) => space,
        other => panic!("not a GuestDiskSpace: {other:?}"),
    }
}

#[test]
fn nfr9_the_daemon_answers_the_host_and_reports_again_after_a_growth() {
    let volume = fake(64 * GIB, 12 * GIB, 0);
    let (to_host, from_daemon) = dsa_guest_channeld::to_host::channel();
    let disk = DataDisk::new(Box::new(volume.clone()), to_host, |_| {});
    assert!(disk.handle(&Body::GuestDiskSpaceQuery(GuestDiskSpaceQuery {})));
    let first = guest_disk_space(&from_daemon.recv_timeout(Duration::from_secs(5)).unwrap());
    assert_eq!(first.total_bytes, 64 * GIB);
    assert!(disk.handle(&Body::GuestDiskReserve(GuestDiskReserve {
        reserve_bytes: 0,
        data_partition_bytes: 512 * GIB,
    })));
    let after = guest_disk_space(&from_daemon.recv_timeout(Duration::from_secs(5)).unwrap());
    assert_eq!(after.total_bytes, 512 * GIB);
    assert_eq!(after.free_bytes, first.free_bytes);
    assert_eq!(after.reserve_bytes, 448 * GIB);
    // A reserve alone gets no answer.
    assert!(disk.handle(&Body::GuestDiskReserve(GuestDiskReserve {
        reserve_bytes: 100 * GIB,
        data_partition_bytes: 512 * GIB,
    })));
    assert!(from_daemon
        .recv_timeout(Duration::from_millis(300))
        .is_err());
    assert_eq!(volume.0.lock().unwrap().reserve, 100 * GIB);
    // Other messages are not the disk's.
    assert!(!disk.handle(&Body::GuestSleepReady(
        dsa_protocol::control::GuestSleepReady {}
    )));
}

/// The reserve file on a real file system: allocated without writing, and given back.
#[cfg(target_os = "linux")]
#[test]
fn nfr9_the_reserve_file_takes_free_space_and_gives_it_back() {
    use dsa_guest_channeld::data_disk::system::SystemVolume;
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("data-disk-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut volume = SystemVolume {
        reserve: dir.join("reserve"),
        meminfo: "/proc/meminfo".into(),
    };
    let before = volume.stat().unwrap();
    // A small reserve, which any test machine has room for.
    let Ok(held) = volume.set_reserve(64 << 20) else {
        // A file system without fallocate, which /data (ext4) always has.
        return;
    };
    assert!(held >= 64 << 20);
    assert_eq!(volume.reserve_bytes().unwrap(), held);
    let during = volume.stat().unwrap();
    assert!(during.free_bytes + (32 << 20) < before.free_bytes + (64 << 20));
    assert_eq!(volume.set_reserve(0).unwrap(), 0);
    assert_eq!(volume.reserve_bytes().unwrap(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}
