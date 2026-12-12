//! The daemon's half of disk space that follows the host: its answers about /data, the use
//! limit it hands /data's ext4 from the host's room, and the boot's step that hands it the
//! host's numbers first, on a volume held in memory.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use dsa_guest_channeld::data_disk::{
    arm_free_watch, build_name, data_space, free_watch_level, limit_for, parse_data_space, report,
    set_room, trim_once, unwritten_from_meminfo, used_bytes, DataDisk, DataVolume, FileSystem,
    FsSpace, HostSpace, FREE_STEP, METADATA_PARTITION_BYTES,
};
use dsa_protocol::control::envelope::Body;
use dsa_protocol::control::{GuestDiskRoom, GuestDiskSpace, GuestDiskSpaceQuery};

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;

/// A /data held in memory: what its ext4 has in use and free, the host's numbers written to
/// it, and a reserve file an older build left.
#[derive(Default)]
struct Volume {
    used: u64,
    free: u64,
    reserve: u64,
    unwritten: u64,
    /// The host's numbers, as written last; `None` until they are.
    host: Option<HostSpace>,
    /// Set to make writing the host's numbers fail.
    refuse_host_space: bool,
    /// The blocks in use on /metadata; `None` makes reading it fail.
    metadata_used: Option<u64>,
    /// The blocks /data counts as in use and never wrote; `None` makes reading them fail.
    unwritten_metadata: Option<u64>,
    /// The metadata of the groups /data grew by, which `used` leaves out.
    uncounted: u64,
    /// What the next read of the group descriptors finds /data grown by, for its metadata.
    grow_while_answering: u64,
    /// The build recorded as having trimmed the disk.
    trimmed: Option<String>,
    /// Set to make trimming /data fail.
    refuse_trim: bool,
    /// Everything done to the disk, in order.
    done: Vec<String>,
    /// Every level the free space watch was set to.
    armed: Vec<u64>,
    /// What Android writes while the next answer is made, after its read of /data: it lands as
    /// the answer reads /metadata.
    write_while_answering: u64,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Volume>>);

impl DataVolume for Fake {
    fn space(&mut self) -> std::io::Result<FsSpace> {
        let v = self.0.lock().unwrap();
        Ok(FsSpace {
            used_bytes: v.used,
            free_bytes: v.free,
            limit_bytes: v.host.map_or(0, |h| h.limit_bytes),
        })
    }

    fn set_host_space(&mut self, space: &HostSpace) -> std::io::Result<()> {
        let mut v = self.0.lock().unwrap();
        if v.refuse_host_space {
            return Err(std::io::Error::other("Permission denied"));
        }
        v.done.push(format!("limit {}", space.limit_bytes));
        v.host = Some(*space);
        Ok(())
    }

    fn reserve_bytes(&mut self) -> std::io::Result<u64> {
        Ok(self.0.lock().unwrap().reserve)
    }

    fn remove_reserve(&mut self) -> std::io::Result<()> {
        let mut v = self.0.lock().unwrap();
        v.done.push("remove reserve".into());
        v.used -= v.reserve;
        v.free += v.reserve;
        v.reserve = 0;
        Ok(())
    }

    fn unwritten_bytes(&mut self) -> u64 {
        self.0.lock().unwrap().unwritten
    }

    fn metadata_used_bytes(&mut self) -> std::io::Result<u64> {
        let mut v = self.0.lock().unwrap();
        let wrote = std::mem::take(&mut v.write_while_answering);
        v.used += wrote;
        v.free -= wrote;
        v.metadata_used
            .ok_or_else(|| std::io::Error::other("Permission denied"))
    }

    fn unwritten_metadata_bytes(&mut self) -> std::io::Result<u64> {
        let mut v = self.0.lock().unwrap();
        let grown = std::mem::take(&mut v.grow_while_answering);
        v.uncounted += grown;
        v.unwritten_metadata
            .ok_or_else(|| std::io::Error::other("init gave no descriptor"))
    }

    fn uncounted_bytes(&mut self) -> std::io::Result<u64> {
        Ok(self.0.lock().unwrap().uncounted)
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

/// A /data whose ext4 has `used` in use and `free` free.
fn fake(used: u64, free: u64) -> Fake {
    Fake(Arc::new(Mutex::new(Volume {
        used,
        free,
        metadata_used: Some(0),
        unwritten_metadata: Some(0),
        ..Volume::default()
    })))
}

/// The host's room: a 1000 GiB volume, `room` for /data, growth below 4 GiB by 8 GiB.
fn room(room: u64) -> GuestDiskRoom {
    GuestDiskRoom {
        volume_bytes: 1000 * GIB,
        room_bytes: room,
        grow_below_bytes: 4 * GIB,
        grow_step_bytes: 8 * GIB,
    }
}

#[test]
fn nfr9_the_daemon_says_how_data_stands() {
    // An ext4 of 16 GiB (it grew from 8), 12 GiB of it in use: the file system's own numbers,
    // never the host volume's that statfs shows.
    let mut volume = fake(12 * GIB, 4 * GIB);
    volume.0.lock().unwrap().unwritten = 300 << 20;
    volume.0.lock().unwrap().metadata_used = Some(9 * MIB);
    assert_eq!(
        report(&mut volume),
        GuestDiskSpace {
            total_bytes: 16 * GIB,
            free_bytes: 4 * GIB,
            unwritten_bytes: 300 << 20,
            error: String::new(),
            used_bytes: 12 * GIB + 9 * MIB,
        }
    );
}

#[test]
fn nfr9_the_reported_use_leaves_out_the_inode_tables_never_written() {
    // ext4 counts every group's whole inode table as in use, but writes only the part that
    // holds used inodes. What it never wrote the host's disk file does not hold, so the use
    // the host compares the file with leaves it out.
    let mut volume = fake(30 * GIB, 2 * GIB);
    volume.0.lock().unwrap().unwritten_metadata = Some(14 * GIB);
    assert_eq!(report(&mut volume).used_bytes, 16 * GIB);
    // Descriptors that cannot be read take nothing off: the file is taken for fuller, never
    // for emptier, than it may be.
    volume.0.lock().unwrap().unwritten_metadata = None;
    assert_eq!(report(&mut volume).used_bytes, 30 * GIB);
    // A reserve file an older build left is in use and never written: the disk file holds
    // nothing for it.
    assert_eq!(
        used_bytes(30 * GIB, 10 * GIB, 0, 6 * MIB),
        20 * GIB + 6 * MIB
    );
}

#[test]
fn nfr9_a_growths_metadata_is_not_taken_off_the_reported_use_twice() {
    // /data's use leaves out the metadata of the groups it grew by, and its group descriptors
    // count nearly all of it as never written: taken off as it is, the file would look as if
    // it held less than it does, by as much. The disk file holds 12 GiB here, and the 2 MiB of
    // bitmaps the growth wrote.
    let mut volume = fake(12 * GIB, 4 * GIB);
    volume.0.lock().unwrap().uncounted = 256 * MIB;
    volume.0.lock().unwrap().unwritten_metadata = Some(254 * MIB);
    let told = report(&mut volume);
    assert_eq!(told.used_bytes, 12 * GIB + 2 * MIB);
    // The room is counted from the use without it, as the limit the kernel checks is.
    assert_eq!(told.total_bytes - told.free_bytes, 12 * GIB);
    // A growth while the answer is made counts as written, so the use is never too low.
    volume.0.lock().unwrap().grow_while_answering = 256 * MIB;
    assert_eq!(report(&mut volume).used_bytes, 12 * GIB + 258 * MIB);
}

#[test]
fn nfr9_a_reserve_that_cannot_be_read_is_an_error_not_a_use() {
    // Counting the reserve as files would make the disk file look full and never compacted.
    struct NoReserve(Fake);
    impl DataVolume for NoReserve {
        fn space(&mut self) -> std::io::Result<FsSpace> {
            self.0.space()
        }
        fn set_host_space(&mut self, space: &HostSpace) -> std::io::Result<()> {
            self.0.set_host_space(space)
        }
        fn reserve_bytes(&mut self) -> std::io::Result<u64> {
            Err(std::io::Error::other("Permission denied"))
        }
        fn remove_reserve(&mut self) -> std::io::Result<()> {
            self.0.remove_reserve()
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
        fn uncounted_bytes(&mut self) -> std::io::Result<u64> {
            Ok(0)
        }
        fn trim(&mut self, fs: FileSystem) -> std::io::Result<u64> {
            self.0.trim(fs)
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
    let fake = fake(12 * GIB, 4 * GIB);
    let mut volume = NoReserve(fake.clone());
    let answer = report(&mut volume);
    assert_eq!(answer.used_bytes, 0);
    assert!(answer.error.contains("reserve file"), "{}", answer.error);
    // Nor is it taken off the limit: it stays, counted as files, so the limit never exceeds
    // the host's room.
    assert_eq!(
        set_room(&mut volume, &room(100 * GIB), 12 * GIB, &|_| {}).unwrap(),
        112 * GIB
    );
    assert_eq!(
        fake.0.lock().unwrap().done,
        [format!("limit {}", 112 * GIB)]
    );
}

#[test]
fn nfr9_a_metadata_that_cannot_be_read_counts_as_wholly_used() {
    let mut volume = fake(12 * GIB, 4 * GIB);
    volume.0.lock().unwrap().metadata_used = None;
    assert_eq!(
        report(&mut volume).used_bytes,
        12 * GIB + METADATA_PARTITION_BYTES
    );
}

#[test]
fn nfr9_the_limit_is_the_reported_use_plus_the_room() {
    let mut volume = fake(12 * GIB, 4 * GIB);
    let limit = set_room(&mut volume, &room(300 * GIB), 12 * GIB, &|_| {}).unwrap();
    assert_eq!(limit, 312 * GIB);
    let host = volume.0.lock().unwrap().host.unwrap();
    assert_eq!(
        host,
        HostSpace {
            volume_bytes: 1000 * GIB,
            limit_bytes: 312 * GIB,
            grow_below_bytes: 4 * GIB,
            grow_step_bytes: 8 * GIB,
        }
    );
    // The room is counted from the use the host was told, not from a later look: what Android
    // wrote since is in both, so it counts twice at worst and never not at all.
    assert_eq!(limit_for(12 * GIB, 0, 300 * GIB), 312 * GIB);
    // A reserve file an older build left goes once the limit is set, so the limit leaves it
    // out, or Android would get it on top of the room.
    assert_eq!(limit_for(20 * GIB, 8 * GIB, 300 * GIB), 312 * GIB);
    // Never zero, which would turn the limit off.
    assert!(limit_for(0, 0, 0) > 0);
}

#[test]
fn nfr9_the_reserve_file_goes_only_after_the_limit_is_set() {
    // A disk from a build that held a reserve file: 20 GiB in use, 8 of them the reserve.
    let mut volume = fake(20 * GIB, 4 * GIB);
    volume.0.lock().unwrap().reserve = 8 * GIB;
    let limit = set_room(&mut volume, &room(300 * GIB), 20 * GIB, &|_| {}).unwrap();
    assert_eq!(limit, 312 * GIB);
    {
        let v = volume.0.lock().unwrap();
        assert_eq!(
            v.done,
            [format!("limit {}", 312 * GIB), "remove reserve".to_string()]
        );
        assert_eq!(v.reserve, 0);
    }
    // When the limit cannot be set, the reserve stays: it is what keeps the free space Android
    // sees to the host's.
    let mut volume = fake(20 * GIB, 4 * GIB);
    volume.0.lock().unwrap().reserve = 8 * GIB;
    volume.0.lock().unwrap().refuse_host_space = true;
    assert!(set_room(&mut volume, &room(300 * GIB), 20 * GIB, &|_| {}).is_err());
    let v = volume.0.lock().unwrap();
    assert!(v.done.is_empty());
    assert_eq!(v.reserve, 8 * GIB);
}

#[test]
fn nfr9_the_boot_hands_data_the_hosts_numbers() {
    assert_eq!(
        parse_data_space("1073741824000 322122547200 4294967296 8589934592"),
        Some(GuestDiskRoom {
            volume_bytes: 1000 * GIB,
            room_bytes: 300 * GIB,
            grow_below_bytes: 4 * GIB,
            grow_step_bytes: 8 * GIB,
        })
    );
    // An older build's disk: the reserve goes after the limit, counted from the use at boot.
    let mut volume = fake(20 * GIB, 4 * GIB);
    volume.0.lock().unwrap().reserve = 8 * GIB;
    let lines = Mutex::new(Vec::new());
    let status = data_space(
        &mut volume,
        "1073741824000 322122547200 4294967296 8589934592",
        &|line| lines.lock().unwrap().push(line.to_string()),
    );
    assert_eq!(status, 0);
    let v = volume.0.lock().unwrap();
    assert_eq!(v.host.unwrap().limit_bytes, 312 * GIB);
    assert_eq!(v.done.last().map(String::as_str), Some("remove reserve"));
    assert!(lines
        .lock()
        .unwrap()
        .iter()
        .any(|l| l.contains("may hold 319488 MiB")));
}

#[test]
fn nfr9_without_host_values_nothing_is_written() {
    // A host that does not follow its volume (Linux, macOS) gives no numbers: /data keeps the
    // size fs_mgr made and shows it as it is, and a reserve file stays where it is.
    for text in ["", "1 2 3", "1 2 3 x"] {
        let mut volume = fake(20 * GIB, 4 * GIB);
        volume.0.lock().unwrap().reserve = 8 * GIB;
        assert_eq!(data_space(&mut volume, text, &|_| {}), 0);
        let v = volume.0.lock().unwrap();
        assert!(v.host.is_none(), "{text:?}");
        assert!(v.done.is_empty(), "{text:?}");
        assert_eq!(v.reserve, 8 * GIB);
    }
}

#[test]
fn nfr9_the_first_trim_on_a_disk_trims_both() {
    let mut volume = fake(12 * GIB, 4 * GIB);
    let lines = Mutex::new(Vec::new());
    let log = |line: &str| lines.lock().unwrap().push(line.to_string());
    assert!(trim_once(&mut volume, "dev.77 1765000000", &log));
    let v = volume.0.lock().unwrap();
    assert_eq!(v.done, ["trim /data", "trim /metadata"]);
    assert_eq!(v.trimmed.as_deref(), Some("dev.77 1765000000"));
    assert!(lines.lock().unwrap().iter().any(|l| l.contains("trimmed")));
}

#[test]
fn nfr9_a_build_trims_once() {
    let mut volume = fake(12 * GIB, 4 * GIB);
    volume.0.lock().unwrap().trimmed = Some("dev.77 1765000000".into());
    assert!(!trim_once(&mut volume, "dev.77 1765000000", &|_| {}));
    assert!(volume.0.lock().unwrap().done.is_empty());
}

#[test]
fn nfr9_a_trim_that_failed_is_tried_again_at_the_next_boot() {
    let mut volume = fake(12 * GIB, 4 * GIB);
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
    let mut volume = fake(12 * GIB, 4 * GIB);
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

fn guest_disk_space(frame: &[u8]) -> GuestDiskSpace {
    match dsa_protocol::decode(frame).unwrap().body {
        Some(Body::GuestDiskSpace(space)) => space,
        other => panic!("not a GuestDiskSpace: {other:?}"),
    }
}

/// Waits until the daemon's thread has armed the watch `count` times.
fn wait_armed(volume: &Fake, count: usize) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while volume.0.lock().unwrap().armed.len() < count && std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
}

#[test]
fn nfr9_the_daemon_answers_the_host_and_takes_its_room() {
    let volume = fake(12 * GIB, 4 * GIB);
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
    assert_eq!(first.total_bytes, 16 * GIB);
    assert_eq!(first.free_bytes, 4 * GIB);
    // The boot's trim came before the first answer, and comes once.
    assert_eq!(
        volume.0.lock().unwrap().done,
        ["trim /data", "trim /metadata"]
    );
    // Android writes 1 GiB before the room arrives: the limit counts from the use the host
    // was told.
    volume.0.lock().unwrap().used += GIB;
    assert!(disk.handle(&Body::GuestDiskRoom(room(300 * GIB))));
    wait_armed(&volume, 2);
    assert_eq!(
        volume.0.lock().unwrap().host.unwrap().limit_bytes,
        312 * GIB
    );
    // A room alone gets no answer.
    assert!(disk.handle(&Body::GuestDiskSpaceQuery(GuestDiskSpaceQuery {})));
    let next = guest_disk_space(&from_daemon.recv_timeout(Duration::from_secs(5)).unwrap());
    assert_eq!(next.total_bytes, 17 * GIB);
    assert!(from_daemon.try_recv().is_err());
    // Other messages are not the disk's.
    assert!(!disk.handle(&Body::GuestSleepReady(
        dsa_protocol::control::GuestSleepReady {}
    )));
}

#[test]
fn nfr9_a_room_before_any_report_is_not_used() {
    let volume = fake(12 * GIB, 4 * GIB);
    let (to_host, _from_daemon) = dsa_guest_channeld::to_host::channel();
    let disk = DataDisk::new(Box::new(volume.clone()), String::new(), to_host, |_| {});
    assert!(disk.handle(&Body::GuestDiskRoom(room(300 * GIB))));
    wait_armed(&volume, 1);
    assert!(volume.0.lock().unwrap().host.is_none());
}

#[test]
fn nfr9_the_daemon_tells_the_host_when_it_wrote_to_the_volume_outside_data() {
    // zram's backing disk is a file on the host's volume, beside the guest's disk: a writeback
    // run takes room the host's last word did not count, and no event on the host says so.
    // The daemon reports without being asked, and the host answers with the room for its
    // volume now.
    let volume = fake(30 * GIB, 2 * GIB);
    let (to_host, from_daemon) = dsa_guest_channeld::to_host::channel();
    let disk = DataDisk::new(Box::new(volume), String::new(), to_host, |_| {});
    disk.tell_host();
    let told = guest_disk_space(&from_daemon.recv_timeout(Duration::from_secs(5)).unwrap());
    assert_eq!(told.total_bytes, 32 * GIB);
}

#[test]
fn nfr9_the_free_space_watch_sits_a_step_below_the_room() {
    // Android's own writes may take a step of the room the host last gave before the guest
    // asks again; near the end, half of what is left, and nothing once nothing is left.
    assert_eq!(FREE_STEP, 256 * MIB);
    assert_eq!(free_watch_level(300 * GIB), 300 * GIB - 256 * MIB);
    assert_eq!(free_watch_level(512 * MIB), 256 * MIB);
    assert_eq!(free_watch_level(300 * MIB), 150 * MIB);
    assert_eq!(free_watch_level(0), 0);
    // With a limit, the room is what it leaves; the file system's own free space does not
    // count, since the kernel grows the file system as it fills.
    let mut volume = fake(30 * GIB, 2 * GIB);
    set_room(&mut volume, &room(300 * GIB), 30 * GIB, &|_| {}).unwrap();
    assert_eq!(arm_free_watch(&mut volume).unwrap(), 300 * GIB - 256 * MIB);
    // Without one, the file system's free space.
    let mut volume = fake(30 * GIB, 2 * GIB);
    assert_eq!(arm_free_watch(&mut volume).unwrap(), 2 * GIB - 256 * MIB);
}

#[test]
fn nfr9_the_guest_asks_the_host_once_its_own_writes_took_a_step() {
    // A host program that keeps a file open while it grows is seen late on the host. The guest
    // arms the kernel's watch after each of the host's messages, a step below the room the
    // limit leaves then; when the kernel says Android's writes went below it, the daemon
    // reports without being asked, and arms the watch again for the room it has then.
    let volume = fake(30 * GIB, 2 * GIB);
    let (to_host, from_daemon) = dsa_guest_channeld::to_host::channel();
    let disk = DataDisk::new(Box::new(volume.clone()), String::new(), to_host, |_| {});
    assert!(disk.handle(&Body::GuestDiskSpaceQuery(GuestDiskSpaceQuery {})));
    guest_disk_space(&from_daemon.recv_timeout(Duration::from_secs(5)).unwrap());
    assert!(disk.handle(&Body::GuestDiskRoom(room(300 * GIB))));
    wait_armed(&volume, 2);
    // The step counts from the room the host gave.
    assert_eq!(volume.0.lock().unwrap().armed[1], 300 * GIB - 256 * MIB);
    // Android writes 300 MiB, past the step; the kernel's notification reaches the daemon as
    // tell_host.
    {
        let mut v = volume.0.lock().unwrap();
        v.used += 300 * MIB;
        v.free -= 300 * MIB;
    }
    disk.tell_host();
    guest_disk_space(&from_daemon.recv_timeout(Duration::from_secs(5)).unwrap());
    // The watch is armed before each answer goes, so it holds the level for the room told.
    assert_eq!(
        volume.0.lock().unwrap().armed[2],
        300 * GIB - 300 * MIB - 256 * MIB
    );
}

#[test]
fn nfr9_the_free_space_watch_counts_its_step_from_the_use_the_host_was_told() {
    // Android keeps writing while the daemon makes its answer. What it wrote after the answer's
    // read takes from the step too: the watch sits a step below the room the host was told
    // of, not a step below a second look, which would let Android write past the step on an
    // old word.
    let volume = fake(30 * GIB, 2 * GIB);
    let mut setup = volume.clone();
    set_room(&mut setup, &room(300 * GIB), 30 * GIB, &|_| {}).unwrap();
    volume.0.lock().unwrap().write_while_answering = 100 * MIB;
    let (to_host, from_daemon) = dsa_guest_channeld::to_host::channel();
    let disk = DataDisk::new(Box::new(volume.clone()), String::new(), to_host, |_| {});
    assert!(disk.handle(&Body::GuestDiskSpaceQuery(GuestDiskSpaceQuery {})));
    let told = guest_disk_space(&from_daemon.recv_timeout(Duration::from_secs(5)).unwrap());
    assert_eq!(told.total_bytes - told.free_bytes, 30 * GIB);
    assert_eq!(volume.0.lock().unwrap().armed, [300 * GIB - 256 * MIB]);
}
