//! The daemon's half of disk space that follows the host: its answers about /data, the reserve
//! it holds, and the growth of /data, on a volume held in memory. The calls on a real /data
//! are checked on Linux where the test can make a file system call of its own.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use dsa_guest_channeld::data_disk::{
    apply, arm_free_watch, build_name, free_watch_level, report, trim_once, unwritten_from_meminfo,
    used_bytes, DataDisk, DataVolume, FileSystem, FsStat, FREE_STEP, METADATA_PARTITION_BYTES,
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
    /// The blocks in use on /metadata; `None` makes reading it fail.
    metadata_used: Option<u64>,
    /// The blocks /data counts as in use and never wrote; `None` makes reading them fail.
    unwritten_metadata: Option<u64>,
    /// The build recorded as having trimmed the disk.
    trimmed: Option<String>,
    /// Set to make trimming /data fail.
    refuse_trim: bool,
    /// Everything done to the disk, in order: "trim /data", "trim /metadata", "relay".
    done: Vec<String>,
    /// Every level the free space watch was set to.
    armed: Vec<u64>,
    /// What Android writes while the next answer is made, after its statfs: it lands as the
    /// answer reads /metadata.
    write_while_answering: u64,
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

    fn metadata_used_bytes(&mut self) -> std::io::Result<u64> {
        let mut v = self.0.lock().unwrap();
        v.used += std::mem::take(&mut v.write_while_answering);
        v.metadata_used
            .ok_or_else(|| std::io::Error::other("Permission denied"))
    }

    fn unwritten_metadata_bytes(&mut self) -> std::io::Result<u64> {
        self.0
            .lock()
            .unwrap()
            .unwritten_metadata
            .ok_or_else(|| std::io::Error::other("init gave no descriptor"))
    }

    fn trim(&mut self, fs: FileSystem) -> std::io::Result<u64> {
        let mut v = self.0.lock().unwrap();
        if fs == FileSystem::Data && v.refuse_trim {
            return Err(std::io::Error::other("Operation not permitted"));
        }
        let name = match fs {
            FileSystem::Data => "trim /data",
            FileSystem::Metadata => "trim /metadata",
        };
        v.done.push(name.into());
        Ok(GIB)
    }

    fn relay_reserve(&mut self) -> std::io::Result<u64> {
        let mut v = self.0.lock().unwrap();
        v.done.push("relay".into());
        Ok(v.reserve)
    }

    fn trimmed_build(&mut self) -> Option<String> {
        self.0.lock().unwrap().trimmed.clone()
    }

    fn record_trimmed(&mut self, build: &str) -> std::io::Result<()> {
        self.0.lock().unwrap().trimmed = Some(build.to_string());
        Ok(())
    }

    fn arm_free_watch(&mut self, below: u64) -> std::io::Result<()> {
        self.0.lock().unwrap().armed.push(below);
        Ok(())
    }
}

fn fake(total: u64, used: u64, reserve: u64) -> Fake {
    Fake(Arc::new(Mutex::new(Volume {
        total,
        used,
        reserve,
        metadata_used: Some(0),
        unwritten_metadata: Some(0),
        ..Volume::default()
    })))
}

const MIB: u64 = 1 << 20;

#[test]
fn nfr9_the_daemon_says_how_data_stands() {
    let mut volume = fake(1000 * GIB, 12 * GIB, 600 * GIB);
    volume.0.lock().unwrap().unwritten = 300 << 20;
    volume.0.lock().unwrap().metadata_used = Some(9 * MIB);
    assert_eq!(
        report(&mut volume),
        GuestDiskSpace {
            total_bytes: 1000 * GIB,
            free_bytes: 388 * GIB,
            reserve_bytes: 600 * GIB,
            unwritten_bytes: 300 << 20,
            error: String::new(),
            used_bytes: 12 * GIB + 9 * MIB,
        }
    );
}

#[test]
fn nfr9_the_reported_use_is_the_file_systems_used_blocks_with_minixdf() {
    // The owner's PC on 2026-12-06 (stat -f /data): 244,577,024 blocks of 4 KiB, 24,824,233
    // free. With minixdf the size counts every block, the file system's own metadata too, so
    // in use is what is not free, less the reserve file, which is allocated and never written.
    let stat = FsStat {
        total_bytes: 244_577_024 * BLOCK,
        free_bytes: 24_824_233 * BLOCK,
        block_bytes: BLOCK,
    };
    let in_use = (244_577_024 - 24_824_233) * BLOCK;
    let reserve = in_use - 14 * GIB;
    assert_eq!(used_bytes(&stat, reserve, 0, 0), 14 * GIB);
    // /metadata's blocks in use count too.
    assert_eq!(used_bytes(&stat, reserve, 0, 6 * MIB), 14 * GIB + 6 * MIB);
    // Never the host volume's numbers: what df shows as used (838 GiB, the reserve in it) is
    // not what the guest uses.
    assert!(used_bytes(&stat, reserve, 0, 0) < in_use / 50);
}

#[test]
fn nfr9_the_reported_use_leaves_out_the_inode_tables_never_written() {
    // ext4 counts every group's whole inode table as in use (about 29 GiB on the owner's
    // 933 GiB /data, with 512-byte inodes), but writes only the part that holds used inodes. What it never wrote
    // the host's disk file does not hold, so the use the host compares the file with leaves it
    // out.
    let mut volume = fake(933 * GIB, 30 * GIB, 600 * GIB);
    volume.0.lock().unwrap().unwritten_metadata = Some(14 * GIB);
    assert_eq!(report(&mut volume).used_bytes, 16 * GIB);
    // Descriptors that cannot be read take nothing off: the file is taken for fuller, never
    // for emptier, than it may be.
    volume.0.lock().unwrap().unwritten_metadata = None;
    assert_eq!(report(&mut volume).used_bytes, 30 * GIB);
}

#[test]
fn nfr9_a_reserve_that_cannot_be_read_is_an_error_not_a_use() {
    // Counting the reserve as files would make the disk file look full and never compacted.
    struct NoReserve(Fake);
    impl DataVolume for NoReserve {
        fn stat(&mut self) -> std::io::Result<FsStat> {
            self.0.stat()
        }
        fn reserve_bytes(&mut self) -> std::io::Result<u64> {
            Err(std::io::Error::other("Permission denied"))
        }
        fn set_reserve(&mut self, bytes: u64) -> std::io::Result<u64> {
            self.0.set_reserve(bytes)
        }
        fn grow(&mut self, blocks: u64) -> std::io::Result<()> {
            self.0.grow(blocks)
        }
        fn unwritten_bytes(&mut self) -> u64 {
            0
        }
        fn metadata_used_bytes(&mut self) -> std::io::Result<u64> {
            Ok(0)
        }
        fn unwritten_metadata_bytes(&mut self) -> std::io::Result<u64> {
            Ok(0)
        }
        fn trim(&mut self, fs: FileSystem) -> std::io::Result<u64> {
            self.0.trim(fs)
        }
        fn relay_reserve(&mut self) -> std::io::Result<u64> {
            self.0.relay_reserve()
        }
        fn trimmed_build(&mut self) -> Option<String> {
            None
        }
        fn record_trimmed(&mut self, _build: &str) -> std::io::Result<()> {
            Ok(())
        }
        fn arm_free_watch(&mut self, below: u64) -> std::io::Result<()> {
            self.0.arm_free_watch(below)
        }
    }
    let answer = report(&mut NoReserve(fake(1000 * GIB, 12 * GIB, 600 * GIB)));
    assert_eq!(answer.used_bytes, 0);
    assert!(answer.error.contains("reserve file"), "{}", answer.error);
}

#[test]
fn nfr9_a_metadata_that_cannot_be_read_counts_as_wholly_used() {
    let mut volume = fake(1000 * GIB, 12 * GIB, 600 * GIB);
    volume.0.lock().unwrap().metadata_used = None;
    assert_eq!(
        report(&mut volume).used_bytes,
        12 * GIB + METADATA_PARTITION_BYTES
    );
}

#[test]
fn nfr9_the_first_trim_on_a_disk_trims_both_then_lays_the_reserve_anew() {
    let mut volume = fake(1000 * GIB, 12 * GIB, 600 * GIB);
    let lines = Mutex::new(Vec::new());
    let log = |line: &str| lines.lock().unwrap().push(line.to_string());
    assert!(trim_once(&mut volume, "dev.77 1765000000", &log));
    let v = volume.0.lock().unwrap();
    // The trim first, so the reserve is laid over blocks it discarded.
    assert_eq!(v.done, ["trim /data", "trim /metadata", "relay"]);
    assert_eq!(v.trimmed.as_deref(), Some("dev.77 1765000000"));
    assert!(lines.lock().unwrap().iter().any(|l| l.contains("trimmed")));
}

#[test]
fn nfr9_a_build_trims_once() {
    let mut volume = fake(1000 * GIB, 12 * GIB, 600 * GIB);
    volume.0.lock().unwrap().trimmed = Some("dev.77 1765000000".into());
    assert!(!trim_once(&mut volume, "dev.77 1765000000", &|_| {}));
    assert!(volume.0.lock().unwrap().done.is_empty());
}

#[test]
fn nfr9_a_new_build_trims_without_laying_the_reserve_anew() {
    // discard has freed every block since the first trim, so the reserve lies on clean ones.
    let mut volume = fake(1000 * GIB, 12 * GIB, 600 * GIB);
    volume.0.lock().unwrap().trimmed = Some("dev.76 1764900000".into());
    assert!(trim_once(&mut volume, "dev.77 1765000000", &|_| {}));
    let v = volume.0.lock().unwrap();
    assert_eq!(v.done, ["trim /data", "trim /metadata"]);
    assert_eq!(v.trimmed.as_deref(), Some("dev.77 1765000000"));
}

#[test]
fn nfr9_a_trim_that_failed_is_tried_again_at_the_next_boot() {
    let mut volume = fake(1000 * GIB, 12 * GIB, 600 * GIB);
    volume.0.lock().unwrap().refuse_trim = true;
    let lines = Mutex::new(Vec::new());
    let log = |line: &str| lines.lock().unwrap().push(line.to_string());
    trim_once(&mut volume, "dev.77 1765000000", &log);
    assert_eq!(volume.0.lock().unwrap().trimmed, None);
    assert!(lines
        .lock()
        .unwrap()
        .iter()
        .any(|l| l.contains("/data could not be trimmed: Operation not permitted")));
}

#[test]
fn nfr9_an_unknown_build_does_not_trim() {
    assert_eq!(build_name("", "1765000000"), "");
    assert_eq!(build_name("15581820.dsaab", ""), "");
    assert_eq!(
        build_name("15581820.dsaab", "1765000000\n"),
        "15581820.dsaab 1765000000"
    );
    let mut volume = fake(1000 * GIB, 12 * GIB, 600 * GIB);
    assert!(!trim_once(&mut volume, "", &|_| {}));
    assert!(volume.0.lock().unwrap().done.is_empty());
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
    let disk = DataDisk::new(
        Box::new(volume.clone()),
        "dev.77 1765000000".into(),
        to_host,
        |_| {},
    );
    // Nothing is trimmed before the host's first message, which comes once Android booted.
    assert!(volume.0.lock().unwrap().done.is_empty());
    assert!(disk.handle(&Body::GuestDiskSpaceQuery(GuestDiskSpaceQuery {})));
    let first = guest_disk_space(&from_daemon.recv_timeout(Duration::from_secs(5)).unwrap());
    assert_eq!(first.total_bytes, 64 * GIB);
    assert_eq!(first.used_bytes, 12 * GIB);
    // The boot's trim came before the first answer, and comes once.
    assert_eq!(
        volume.0.lock().unwrap().done,
        ["trim /data", "trim /metadata", "relay"]
    );
    assert!(disk.handle(&Body::GuestDiskReserve(GuestDiskReserve {
        reserve_bytes: 0,
        data_partition_bytes: 512 * GIB,
    })));
    let after = guest_disk_space(&from_daemon.recv_timeout(Duration::from_secs(5)).unwrap());
    assert_eq!(after.total_bytes, 512 * GIB);
    assert_eq!(after.free_bytes, first.free_bytes);
    assert_eq!(after.reserve_bytes, 448 * GIB);
    // A reserve alone gets no answer: the next frame is the answer to the query sent after it,
    // which the daemon takes in order, so it already holds the reserve.
    assert!(disk.handle(&Body::GuestDiskReserve(GuestDiskReserve {
        reserve_bytes: 100 * GIB,
        data_partition_bytes: 512 * GIB,
    })));
    assert!(disk.handle(&Body::GuestDiskSpaceQuery(GuestDiskSpaceQuery {})));
    let next = guest_disk_space(&from_daemon.recv_timeout(Duration::from_secs(5)).unwrap());
    assert_eq!(next.reserve_bytes, 100 * GIB);
    assert!(from_daemon.try_recv().is_err());
    assert_eq!(volume.0.lock().unwrap().reserve, 100 * GIB);
    assert_eq!(volume.0.lock().unwrap().done.len(), 3);
    // Other messages are not the disk's.
    assert!(!disk.handle(&Body::GuestSleepReady(
        dsa_protocol::control::GuestSleepReady {}
    )));
}

#[test]
fn nfr9_the_daemon_tells_the_host_when_it_wrote_to_the_volume_outside_data() {
    // zram's backing disk is a file on the host's volume, beside the guest's disk: a writeback
    // run takes room the reserve did not count, and no event on the host says so. The daemon
    // reports without being asked, and the host answers with the reserve for its volume now.
    let volume = fake(933 * GIB, 30 * GIB, 600 * GIB);
    let (to_host, from_daemon) = dsa_guest_channeld::to_host::channel();
    let disk = DataDisk::new(Box::new(volume), String::new(), to_host, |_| {});
    disk.tell_host();
    let told = guest_disk_space(&from_daemon.recv_timeout(Duration::from_secs(5)).unwrap());
    assert_eq!(told.total_bytes, 933 * GIB);
    assert_eq!(told.reserve_bytes, 600 * GIB);
}

#[test]
fn nfr9_the_free_space_watch_sits_a_step_below_the_free_space() {
    // Android's own writes may take a step of what the host last gave before the guest asks
    // again; near the end, half of what is left, and nothing once nothing is free.
    assert_eq!(FREE_STEP, 256 * MIB);
    assert_eq!(free_watch_level(300 * GIB), 300 * GIB - 256 * MIB);
    assert_eq!(free_watch_level(512 * MIB), 256 * MIB);
    assert_eq!(free_watch_level(300 * MIB), 150 * MIB);
    assert_eq!(free_watch_level(0), 0);
    let mut volume = fake(933 * GIB, 30 * GIB, 600 * GIB);
    assert_eq!(arm_free_watch(&mut volume).unwrap(), 303 * GIB - 256 * MIB);
    assert_eq!(volume.0.lock().unwrap().armed, [303 * GIB - 256 * MIB]);
}

#[test]
fn nfr9_the_guest_asks_the_host_once_its_own_writes_took_a_step() {
    // A host program that keeps a file open while it grows is seen late on the host. The guest
    // arms the kernel's watch after each of the host's messages, a step below what it has free
    // then; when the kernel says Android's writes went below it, the daemon reports without
    // being asked, and arms the watch again for the free space it has then.
    let volume = fake(933 * GIB, 30 * GIB, 600 * GIB);
    let (to_host, from_daemon) = dsa_guest_channeld::to_host::channel();
    let disk = DataDisk::new(Box::new(volume.clone()), String::new(), to_host, |_| {});
    assert!(disk.handle(&Body::GuestDiskSpaceQuery(GuestDiskSpaceQuery {})));
    let first = guest_disk_space(&from_daemon.recv_timeout(Duration::from_secs(5)).unwrap());
    assert_eq!(first.free_bytes, 303 * GIB);
    // Android writes: 300 MiB, past the step.
    volume.0.lock().unwrap().used += 300 * MIB;
    // The kernel's notification reaches the daemon as tell_host.
    disk.tell_host();
    let told = guest_disk_space(&from_daemon.recv_timeout(Duration::from_secs(5)).unwrap());
    assert_eq!(told.free_bytes, 303 * GIB - 300 * MIB);
    // The watch is armed before each answer goes, so it holds the level for the free space told.
    assert_eq!(
        volume.0.lock().unwrap().armed,
        [303 * GIB - 256 * MIB, 303 * GIB - 300 * MIB - 256 * MIB]
    );
    // The host's reserve, which takes free space, sets it again below what is left.
    assert!(disk.handle(&Body::GuestDiskReserve(GuestDiskReserve {
        reserve_bytes: 601 * GIB,
        data_partition_bytes: 0,
    })));
    // A reserve alone gets no answer, so the watch is waited for.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while volume.0.lock().unwrap().armed.len() < 3 && std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(
        volume.0.lock().unwrap().armed[2],
        302 * GIB - 300 * MIB - 256 * MIB
    );
}

#[test]
fn nfr9_the_free_space_watch_counts_its_step_from_the_free_space_the_host_was_told() {
    // Android keeps writing while the daemon makes its answer. What it wrote after the answer's
    // statfs takes from the step too: the watch sits a step below what the host was told, not a
    // step below a second look, which would let Android write past the step on an old word.
    let volume = fake(933 * GIB, 30 * GIB, 600 * GIB);
    volume.0.lock().unwrap().write_while_answering = 100 * MIB;
    let (to_host, from_daemon) = dsa_guest_channeld::to_host::channel();
    let disk = DataDisk::new(Box::new(volume.clone()), String::new(), to_host, |_| {});
    assert!(disk.handle(&Body::GuestDiskSpaceQuery(GuestDiskSpaceQuery {})));
    let told = guest_disk_space(&from_daemon.recv_timeout(Duration::from_secs(5)).unwrap());
    assert_eq!(told.free_bytes, 303 * GIB);
    assert_eq!(volume.0.lock().unwrap().armed, [303 * GIB - 256 * MIB]);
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
        trimmed: dir.join("trimmed"),
        metadata: dir.to_string_lossy().into_owned(),
        userdata: None,
        free_watch: None,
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
