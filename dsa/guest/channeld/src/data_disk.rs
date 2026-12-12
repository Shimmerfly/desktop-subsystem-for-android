//! The guest's half of disk space that follows the host: `/data` shown as large as the host
//! volume that holds the guest's disk, its free space what that volume has free for it, and
//! its ext4 only as large as what the guest writes.
//!
//! DSA's kernel does the work in `/data`'s ext4, through files in `/sys/fs/ext4/<device>/`
//! ([`SYSFS_EXT4`]): `host_volume_bytes` is the size statfs shows, `use_limit_bytes` the most
//! the file system may have in use (its own metadata included), past which an allocation fails
//! with "no space" and which statfs shows as free less what is in use, and `grow_below_bytes`
//! and `grow_step_bytes` make the kernel grow the file system online, by itself, as it fills,
//! before an allocation would fail. `used_bytes` and `fs_free_bytes` say how the file system
//! itself stands. The daemon only hands the kernel the host's numbers:
//! - At boot, before Android starts, init runs [`DATA_SPACE_MODE`] with the numbers the host put
//!   in the boot's bootconfig ([`parse_data_space`], [`data_space`]): the limit is what `/data`
//!   has in use then plus the host's room. A disk from a build that held a reserve file to take
//!   free space loses the file then, only once the limit stands in for it ([`set_room`]).
//! - `GuestDiskSpaceQuery`: it answers with `GuestDiskSpace`, how `/data` stands: the file
//!   system's own size and free space, the data written but not yet on the disk (`Dirty` and
//!   `Writeback` in `/proc/meminfo`), which takes room on the host once it lands, and the
//!   blocks in use on `/data` and `/metadata` that the host's disk file holds, less the inode
//!   tables ext4 never wrote ([`used_bytes`], [`crate::ext4_groups`]): what the host's disk
//!   file must hold at least, which the host compares the file with after Android stops. The
//!   daemon remembers what the file system had in use in that answer: the host's room is
//!   counted from it. It also reports without being asked when it wrote to the host's volume
//!   outside `/data` ([`DataDisk::tell_host`]).
//! - `GuestDiskRoom`: the limit becomes the use it last reported plus the room the host gives,
//!   with the host volume's size and the growth's numbers ([`set_room`]).
//! - Once for each build, at the host's first message of the boot, it trims both file systems
//!   ([`trim_once`]). `discard` gives the host back each block freed while it is mounted, but
//!   not what was freed before: on a disk from a build without `discard`, or one whose file was
//!   not sparse yet, the blocks freed then still hold old data in the host's file, and neither
//!   a discard nor the host's compaction reaches them. `FITRIM` discards every free block.
//! - Android's own writes take the same room from `/data` and from the host volume, so they
//!   need no new room while the host's last word holds. A host program that keeps a file open
//!   while it grows is seen late by the host's volume watch, so the guest asks before its own
//!   writes go far on an old word: after each message it arms the kernel's free space watch on
//!   `/data` ([`FREE_WATCH`]) at [`free_watch_level`], a step ([`FREE_STEP`]) below the room
//!   the limit left when the host was last told or answered, and when the kernel says an
//!   allocation went below it, the daemon tells the host how `/data` stands
//!   ([`DataDisk::tell_host`]); the host answers with the room its volume has then. Nothing
//!   wakes until Android's writes have taken that step, so a guest that dozes and writes
//!   nothing wakes nothing.
//!
//! The work runs on a thread of its own, so the router never waits on a file system call. The
//! calls are behind [`DataVolume`], so the rules here run and are tested off Android.

use crate::to_host::ToHost;
use std::io;
use std::sync::mpsc::{self, Sender};
use std::sync::Mutex;

use dsa_protocol::control::envelope::Body;
use dsa_protocol::control::{Envelope, GuestDiskRoom, GuestDiskSpace};

/// The daemon's folder on `/data` for this, which `dsa-channeld.rc` makes, as the system user.
pub const DIR: &str = "/data/vendor/dsa/disk";
/// The reserve file builds before this one kept in [`DIR`], allocated and never written, to
/// take free space from `/data`. The use limit does that now, and the file goes once it is set.
pub const RESERVE: &str = "/data/vendor/dsa/disk/reserve";
/// What the kernel says of the memory, where the unwritten data is.
pub const MEMINFO: &str = "/proc/meminfo";
/// The build whose boot last trimmed the disk ([`trim_once`]).
pub const TRIMMED: &str = "/data/vendor/dsa/disk/trimmed";
/// The other file system on the guest's disk, mounted with `discard` and `minixdf` like `/data`.
pub const METADATA: &str = "/metadata";
/// Where ext4 keeps a folder for each mounted file system, named after its block device.
pub const SYSFS_EXT4: &str = "/sys/fs/ext4";
/// The kernel's free space watch, a file in `/sys/fs/ext4/<device>/` (DSA's kernel adds it): a
/// byte count written there is notified once, as `POLLPRI`, by the first allocation that
/// leaves less free (less room under the use limit, while one is set), and then cleared.
pub const FREE_WATCH: &str = "free_watch";
/// The files in `/sys/fs/ext4/<device>/` DSA's kernel adds for the host's space: what statfs
/// shows as the size, the most the file system may have in use, when it grows and by how much,
/// and how it stands itself.
pub const HOST_VOLUME: &str = "host_volume_bytes";
pub const USE_LIMIT: &str = "use_limit_bytes";
pub const GROW_BELOW: &str = "grow_below_bytes";
pub const GROW_STEP: &str = "grow_step_bytes";
pub const USED: &str = "used_bytes";
pub const FS_FREE: &str = "fs_free_bytes";
/// The metadata of the groups the file system grew by since it was mounted, which `used_bytes`
/// leaves out: a growth takes nothing from the room statfs shows.
pub const UNCOUNTED: &str = "uncounted_bytes";
/// How much of the room Android's own writes take before the guest asks the host again. It is
/// the host's own step for its volume, and less than the margin the host keeps (512 MiB), so
/// what a host program took unseen since the last answer is found before Android's writes
/// could reach it.
pub const FREE_STEP: u64 = 256 << 20;
/// The command line mode init runs at `post-fs-data`, with the host's numbers from the boot's
/// bootconfig as its argument ([`data_space`]).
pub const DATA_SPACE_MODE: &str = "--data-space";
/// The least use limit written: the kernel keeps it in whole blocks, and zero turns it off.
pub const LEAST_LIMIT: u64 = 4096;

/// A file system on the guest's disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileSystem {
    Data,
    Metadata,
}

impl FileSystem {
    fn name(self) -> &'static str {
        match self {
            FileSystem::Data => "/data",
            FileSystem::Metadata => METADATA,
        }
    }
}

/// How `/data`'s ext4 stands, as the kernel's files for it say (not statfs, which shows the
/// host volume's numbers once a limit is set).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FsSpace {
    /// What the file system has in use, its own metadata included, and what writes have
    /// claimed but not placed yet.
    pub used_bytes: u64,
    /// Its free space no write has claimed yet.
    pub free_bytes: u64,
    /// The use limit in force, zero for none.
    pub limit_bytes: u64,
}

impl FsSpace {
    /// What `/data` may still take: the room the limit leaves, or the file system's own free
    /// space while no limit is set.
    pub fn room_left(&self) -> u64 {
        if self.limit_bytes > 0 {
            self.limit_bytes.saturating_sub(self.used_bytes)
        } else {
            self.free_bytes
        }
    }
}

/// What the daemon writes to `/data`'s ext4 for the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostSpace {
    pub volume_bytes: u64,
    pub limit_bytes: u64,
    pub grow_below_bytes: u64,
    pub grow_step_bytes: u64,
}

/// The file system calls on `/data` the daemon makes.
pub trait DataVolume: Send + 'static {
    /// How `/data`'s ext4 stands now.
    fn space(&mut self) -> io::Result<FsSpace>;
    /// Hands the host's numbers to `/data`'s ext4: the growth's first, then the volume's size,
    /// then the limit, which is what makes the kernel show the volume.
    fn set_host_space(&mut self, space: &HostSpace) -> io::Result<()>;
    /// What a reserve file from an older build holds (zero when there is none).
    fn reserve_bytes(&mut self) -> io::Result<u64>;
    /// Removes that reserve file.
    fn remove_reserve(&mut self) -> io::Result<()>;
    /// The data written that is not on the disk yet.
    fn unwritten_bytes(&mut self) -> u64;
    /// The blocks in use on `/metadata` (statfs; mounted with `minixdf`, so its own metadata
    /// counts).
    fn metadata_used_bytes(&mut self) -> io::Result<u64>;
    /// The blocks of `/data` its file system counts as in use but never wrote: the inode
    /// tables past each group's used inodes and the bitmaps of groups never used
    /// ([`crate::ext4_groups::unwritten_bytes`]). The host's disk file holds nothing for them.
    fn unwritten_metadata_bytes(&mut self) -> io::Result<u64>;
    /// The metadata of the groups `/data` grew by since it was mounted, which its use
    /// ([`FsSpace::used_bytes`]) leaves out.
    fn uncounted_bytes(&mut self) -> io::Result<u64>;
    /// Discards every free block of `fs` (`FITRIM`) and returns the bytes the kernel trimmed.
    fn trim(&mut self, fs: FileSystem) -> io::Result<u64>;
    /// The build whose boot last trimmed the disk, `None` when no boot has.
    fn trimmed_build(&mut self) -> Option<String>;
    /// Records that `build`'s boot trimmed the disk.
    fn record_trimmed(&mut self, build: &str) -> io::Result<()>;
    /// Sets the kernel's free space watch on `/data` to `below` bytes (zero clears it).
    fn arm_free_watch(&mut self, below: u64) -> io::Result<()>;
}

/// Where the free space watch goes for `/data` with `room` bytes it may still take: a step
/// below it, or half of it once less than two steps are left, so the guest still asks before
/// the last of it goes. Zero (no watch) when nothing is left.
pub fn free_watch_level(room: u64) -> u64 {
    room - FREE_STEP.min(room / 2)
}

/// Arms the free space watch for `/data` as it stands now, and returns the level.
pub fn arm_free_watch(volume: &mut dyn DataVolume) -> io::Result<u64> {
    let room = volume.space()?.room_left();
    arm_free_watch_for(volume, room)
}

/// Arms the free space watch for `/data` with `room` bytes left, the room as the host last
/// counted it, and returns the level.
pub fn arm_free_watch_for(volume: &mut dyn DataVolume, room: u64) -> io::Result<u64> {
    let level = free_watch_level(room);
    volume.arm_free_watch(level)?;
    Ok(level)
}

/// The blocks the guest's disk holds, for `/data` with `in_use` bytes in use (the metadata of
/// the groups it grew by, [`UNCOUNTED`], included), of which a reserve file holds `reserve`
/// and `unwritten` are its own metadata never written, and `/metadata` using `metadata`. Both
/// kinds of block are in use and never written, so the host's file holds nothing for them.
pub fn used_bytes(in_use: u64, reserve: u64, unwritten: u64, metadata: u64) -> u64 {
    in_use
        .saturating_sub(reserve)
        .saturating_sub(unwritten)
        .saturating_add(metadata)
}

/// The unwritten data in `meminfo`, the text of `/proc/meminfo`: `Dirty` and `Writeback`.
pub fn unwritten_from_meminfo(meminfo: &str) -> u64 {
    meminfo
        .lines()
        .filter_map(|line| {
            let (key, rest) = line.split_once(':')?;
            if key != "Dirty" && key != "Writeback" {
                return None;
            }
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            Some(kb * 1024)
        })
        .sum()
}

/// The answer to `GuestDiskSpaceQuery`.
pub fn report(volume: &mut dyn DataVolume) -> GuestDiskSpace {
    answer(volume).0
}

/// The answer to `GuestDiskSpaceQuery`, and how `/data`'s ext4 stood for it (`None` when it
/// could not be read).
fn answer(volume: &mut dyn DataVolume) -> (GuestDiskSpace, Option<FsSpace>) {
    let failed = |error: String| {
        (
            GuestDiskSpace {
                error,
                ..GuestDiskSpace::default()
            },
            None,
        )
    };
    let space = match volume.space() {
        Ok(space) => space,
        Err(e) => return failed(format!("/data's ext4 could not be read: {e}")),
    };
    let reserve = match volume.reserve_bytes() {
        Ok(reserve) => reserve,
        Err(e) => return failed(format!("the reserve file on /data could not be read: {e}")),
    };
    // /metadata is a 64 MiB partition; one that cannot be read counts as wholly used, so the
    // host never takes the disk file for fuller than it is.
    let metadata = volume
        .metadata_used_bytes()
        .unwrap_or(METADATA_PARTITION_BYTES);
    // Descriptors that cannot be read take nothing off: the host then takes the disk file for
    // fuller than it may be, never for emptier.
    let unwritten = volume.unwritten_metadata_bytes().unwrap_or(0);
    // The descriptors are those of the groups /data grew by too, which its use leaves out.
    // Read after them: a growth in between then counts as written, never the other way.
    let uncounted = match volume.uncounted_bytes() {
        Ok(uncounted) => uncounted,
        Err(e) => return failed(format!("/data's ext4 could not be read: {e}")),
    };
    let in_use = space.used_bytes.saturating_add(uncounted);
    let told = GuestDiskSpace {
        total_bytes: space.used_bytes.saturating_add(space.free_bytes),
        free_bytes: space.free_bytes,
        unwritten_bytes: volume.unwritten_bytes(),
        error: String::new(),
        used_bytes: used_bytes(in_use, reserve, unwritten, metadata),
    };
    (told, Some(space))
}

/// The host's numbers in the bootconfig value `text`: the host volume's size, the room, when
/// the file system grows and by how much, in bytes, separated by spaces. `None` when `text`
/// is empty (a host that does not follow its volume) or not four numbers.
pub fn parse_data_space(text: &str) -> Option<GuestDiskRoom> {
    let numbers: Vec<u64> = text
        .split_whitespace()
        .map(|n| n.parse().ok())
        .collect::<Option<_>>()?;
    let [volume_bytes, room_bytes, grow_below_bytes, grow_step_bytes] = numbers[..] else {
        return None;
    };
    Some(GuestDiskRoom {
        volume_bytes,
        room_bytes,
        grow_below_bytes,
        grow_step_bytes,
    })
}

/// The use limit for the host's `room` beyond `reported_use`, what `/data` had in use when the
/// host counted the room, of which a reserve file holds `reserve`: the file goes once the limit
/// is set, so the limit leaves it out, or the guest would get the reserve on top of the room.
pub fn limit_for(reported_use: u64, reserve: u64, room: u64) -> u64 {
    reported_use
        .saturating_sub(reserve)
        .saturating_add(room)
        .max(LEAST_LIMIT)
}

/// Hands the host's `room`, counted from `reported_use`, to `/data`'s ext4, and returns the
/// limit set. A reserve file from an older build is removed only after the limit is set: until
/// then it is what keeps the free space Android sees to the host's. One that cannot be read is
/// counted as files and left, so the limit is never higher than the host's room.
pub fn set_room(
    volume: &mut dyn DataVolume,
    room: &GuestDiskRoom,
    reported_use: u64,
    log: &dyn Fn(&str),
) -> io::Result<u64> {
    let reserve = match volume.reserve_bytes() {
        Ok(reserve) => reserve,
        Err(e) => {
            log(&format!(
                "disk: the reserve file on /data could not be read, so it stays and counts as \
                 files: {e}"
            ));
            0
        }
    };
    let limit = limit_for(reported_use, reserve, room.room_bytes);
    volume.set_host_space(&HostSpace {
        volume_bytes: room.volume_bytes,
        limit_bytes: limit,
        grow_below_bytes: room.grow_below_bytes,
        grow_step_bytes: room.grow_step_bytes,
    })?;
    if reserve > 0 {
        match volume.remove_reserve() {
            Ok(()) => log(&format!(
                "disk: removed the reserve file's {} MiB, which the use limit stands in for",
                reserve >> 20
            )),
            Err(e) => log(&format!(
                "disk: the reserve file could not be removed, so /data has {} MiB less room than \
                 the host gives: {e}",
                reserve >> 20
            )),
        }
    }
    Ok(limit)
}

/// The boot's step ([`DATA_SPACE_MODE`]): hands the host's numbers in `text`, the bootconfig's
/// value, to `/data`'s ext4, counted from what it has in use now. Without numbers it writes
/// nothing: the file system keeps the size fs_mgr made and shows it as it is. Returns the exit
/// status, 0 whatever happened, since Android boots either way.
pub fn data_space(volume: &mut dyn DataVolume, text: &str, say: &dyn Fn(&str)) -> i32 {
    let Some(room) = parse_data_space(text) else {
        if !text.trim().is_empty() {
            say(&format!(
                "disk: the host's numbers for /data ({text:?}) are not four byte counts, so \
                 /data shows its own size"
            ));
        }
        return 0;
    };
    let in_use = match volume.space() {
        Ok(space) => space.used_bytes,
        Err(e) => {
            say(&format!(
                "disk: /data's ext4 could not be read, so it shows its own size until the host \
                 answers: {e}"
            ));
            return 0;
        }
    };
    match set_room(volume, &room, in_use, say) {
        Ok(limit) => say(&format!(
            "disk: /data shows the host volume's {} MiB and may hold {} MiB",
            room.volume_bytes >> 20,
            limit >> 20
        )),
        Err(e) => say(&format!(
            "disk: the host's numbers could not be handed to /data, so it shows its own size \
             until the host answers: {e}"
        )),
    }
    0
}

/// The name [`trim_once`] records for a build: its number and the time it was made, empty when
/// either is unknown.
pub fn build_name(incremental: &str, date_utc: &str) -> String {
    let (incremental, date_utc) = (incremental.trim(), date_utc.trim());
    if incremental.is_empty() || date_utc.is_empty() {
        return String::new();
    }
    format!("{incremental} {date_utc}")
}

/// The size of `/metadata`'s partition, which the host makes.
pub const METADATA_PARTITION_BYTES: u64 = 64 << 20;

/// Trims the guest's disk when the boot of `build` has not ([`DataVolume::trimmed_build`]),
/// and says whether it did. `/data` and `/metadata` are trimmed. The build is recorded once
/// `/data` is trimmed, so a failed trim is tried again at the next boot.
pub fn trim_once(volume: &mut dyn DataVolume, build: &str, log: &dyn Fn(&str)) -> bool {
    if build.is_empty() {
        log("disk: the build is not known, so the disk is not trimmed this boot");
        return false;
    }
    if volume.trimmed_build().as_deref() == Some(build) {
        return false;
    }
    let mut done = true;
    for fs in [FileSystem::Data, FileSystem::Metadata] {
        match volume.trim(fs) {
            Ok(bytes) => log(&format!(
                "disk: trimmed {} MiB on {}, which the host's disk file gives back",
                bytes >> 20,
                fs.name()
            )),
            Err(e) => {
                log(&format!("disk: {} could not be trimmed: {e}", fs.name()));
                done &= fs != FileSystem::Data;
            }
        }
    }
    if done {
        if let Err(e) = volume.record_trimmed(build) {
            log(&format!(
                "disk: the trim could not be recorded, so the next boot trims again: {e}"
            ));
        }
    }
    true
}

/// The daemon's handler of the host's disk messages, which works on a thread of its own.
pub struct DataDisk {
    work: Mutex<Sender<Body>>,
}

impl DataDisk {
    /// Handles the host's disk messages on `volume`, sending the answers to `to_host` and the
    /// log lines to `log`. `build` names the running build: its boot trims the disk once, at
    /// the host's first message, which comes once Android has booted ([`trim_once`]).
    pub fn new(
        mut volume: Box<dyn DataVolume>,
        build: String,
        to_host: ToHost,
        log: fn(&str),
    ) -> DataDisk {
        let (work, jobs) = mpsc::channel::<Body>();
        let spawned = std::thread::Builder::new()
            .name("data-disk".into())
            .spawn(move || {
                let mut trim = Some(build);
                let mut watch_failed = false;
                // What /data had in use in the last answer, and the limit in force then: the
                // host counts its room from that use.
                let mut reported: Option<FsSpace> = None;
                for body in jobs {
                    // Before the answer, so the use it reports is the trimmed disk's.
                    if let Some(build) = trim.take() {
                        trim_once(volume.as_mut(), &build, &log);
                        // Said once a boot: every report then counts the inode tables ext4
                        // never wrote as written, so the host keeps a disk file that holds
                        // more than Android uses.
                        if let Err(e) = volume.unwritten_metadata_bytes() {
                            log(&format!(
                                "disk: /data's group descriptors could not be read, so the use \
                                 the host is told counts every inode table as written: {e}"
                            ));
                        }
                    }
                    // The room the watch counts its step from: what the host was told or gave,
                    // not a second look, which would start the step after what Android wrote
                    // meanwhile. `None` arms it for /data as it is now.
                    let (told, room) = match body {
                        Body::GuestDiskSpaceQuery(_) => {
                            let (told, space) = answer(volume.as_mut());
                            if space.is_some() {
                                reported = space;
                            }
                            (Some(told), space.map(|space| space.room_left()))
                        }
                        Body::GuestDiskRoom(room) => match reported {
                            Some(at) => {
                                match set_room(volume.as_mut(), &room, at.used_bytes, &log) {
                                    Ok(limit) => {
                                        reported = Some(FsSpace {
                                            limit_bytes: limit,
                                            ..at
                                        });
                                        (None, Some(room.room_bytes))
                                    }
                                    Err(e) => {
                                        log(&format!(
                                            "disk: the host's room could not be handed to \
                                             /data: {e}"
                                        ));
                                        (None, None)
                                    }
                                }
                            }
                            None => {
                                log("disk: the host gave room before the guest said how /data \
                                     stands, so it is not used");
                                (None, None)
                            }
                        },
                        _ => (None, None),
                    };
                    // The watch is set before the answer goes, so it is in place by the time
                    // the host acts on it.
                    let armed = match room {
                        Some(room) => arm_free_watch_for(volume.as_mut(), room),
                        None => arm_free_watch(volume.as_mut()),
                    };
                    if let Some(space) = told {
                        let _ = to_host.send(dsa_protocol::encode(&Envelope {
                            body: Some(Body::GuestDiskSpace(space)),
                        }));
                    }
                    match armed {
                        Ok(_) => watch_failed = false,
                        Err(e) => {
                            if !std::mem::replace(&mut watch_failed, true) {
                                log(&format!(
                                    "disk: the free space watch on /data could not be set, so \
                                     the host is asked only at its own events: {e}"
                                ));
                            }
                        }
                    }
                }
            });
        if let Err(e) = spawned {
            log(&format!(
                "disk: no thread for /data's space could be started: {e}"
            ));
        }
        DataDisk {
            work: Mutex::new(work),
        }
    }

    /// Tells the host how `/data` stands without its asking: the guest wrote to the host's
    /// volume past `/data` (zram's backing disk), so the volume has less free than the room
    /// was counted for, and no event on the host says so; or Android's own writes took a step
    /// of the room the host last gave it ([`FREE_WATCH`]), and the host's word may be old.
    pub fn tell_host(&self) {
        let _ = self
            .work
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(Body::GuestDiskSpaceQuery(Default::default()));
    }

    /// Takes the host's message `body` when it is one about the disk, and says whether it was.
    pub fn handle(&self, body: &Body) -> bool {
        if !matches!(body, Body::GuestDiskSpaceQuery(_) | Body::GuestDiskRoom(_)) {
            return false;
        }
        let _ = self
            .work
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(body.clone());
        true
    }
}

/// `/data` itself, through its ext4 files in `/sys/fs/ext4/<device>/`.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod system {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::os::unix::io::AsRawFd;
    use std::path::{Path, PathBuf};

    use super::{DataVolume, FileSystem, FsSpace, HostSpace};
    use crate::app_cgroups::system::{with_capability, CAP_DAC_OVERRIDE, CAP_SYS_ADMIN};

    /// `FITRIM`, `_IOWR('X', 121, struct fstrim_range)`: discards a mounted file system's free
    /// blocks. The kernel asks `CAP_SYS_ADMIN` of the caller.
    pub const FITRIM: u32 = 0xC018_5879;

    /// `struct fstrim_range`: the range to trim, and on return the bytes trimmed in `len`.
    #[repr(C)]
    struct FstrimRange {
        start: u64,
        len: u64,
        minlen: u64,
    }

    fn statfs_used(path: &str) -> io::Result<u64> {
        let name = std::ffi::CString::new(path)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: a NUL-terminated path and a statfs buffer.
        if unsafe { libc::statfs(name.as_ptr(), &mut stat) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let block = stat.f_bsize as u64;
        Ok((stat.f_blocks as u64)
            .saturating_sub(stat.f_bfree as u64)
            .saturating_mul(block))
    }

    /// `FITRIM` on the file system `file` is on, with `CAP_SYS_ADMIN` in effect for this call
    /// alone.
    fn fitrim(file: &File) -> io::Result<u64> {
        let mut range = FstrimRange {
            start: 0,
            len: u64::MAX,
            minlen: 0,
        };
        with_capability(CAP_SYS_ADMIN, || {
            // SAFETY: an open descriptor and a pointer to a fstrim_range the kernel updates.
            let done = unsafe {
                libc::ioctl(
                    file.as_raw_fd(),
                    FITRIM as _,
                    &mut range as *mut FstrimRange,
                )
            };
            // The error is read here, before the capability is taken out again.
            if done != 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        })??;
        Ok(range.len)
    }

    /// Opens a file of ext4's sysfs folder. ext4 makes them root's, mode 0600 for those the
    /// daemon writes, and the daemon runs as the system user: `CAP_DAC_OVERRIDE` is in effect
    /// for the open alone (init gives it, `dsa-channeld.rc`).
    pub fn open_sysfs(path: &Path, write: bool) -> io::Result<File> {
        with_capability(CAP_DAC_OVERRIDE, || {
            OpenOptions::new()
                .read(!write)
                .write(write)
                .custom_flags(libc::O_CLOEXEC)
                .open(path)
        })?
    }

    fn read_number(path: &Path) -> io::Result<u64> {
        use std::io::Read;
        let mut text = String::new();
        open_sysfs(path, false)?.read_to_string(&mut text)?;
        text.trim().parse().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} holds {:?}, not a number", path.display(), text.trim()),
            )
        })
    }

    fn write_number(path: &Path, value: u64) -> io::Result<()> {
        use std::io::Write;
        open_sysfs(path, true)?
            .write_all(value.to_string().as_bytes())
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
    }

    /// `/data`, with its ext4 folder found from `dir` (a folder on it), the reserve file of an
    /// older build at `reserve`, the memory statistics at `meminfo`, the record of the last
    /// trim at `trimmed`, and the other file system on the disk at `metadata`.
    pub struct SystemVolume {
        pub dir: PathBuf,
        pub reserve: PathBuf,
        pub meminfo: PathBuf,
        pub trimmed: PathBuf,
        pub metadata: String,
        /// `/data`'s partition, read only, through the descriptor init opens for the daemon
        /// (`file /dev/block/by-name/userdata r` in `dsa-channeld.rc`): the daemon may not open
        /// the device itself. Taken from init once, at the first report.
        pub userdata: Option<io::Result<crate::ext4_groups::system::Device>>,
        /// `/data`'s folder in `/sys/fs/ext4`, found at the first call ([`ext4_sysfs_dir`]).
        pub sysfs: Option<PathBuf>,
    }

    impl SystemVolume {
        /// The running system's `/data`.
        pub fn of_system() -> SystemVolume {
            SystemVolume {
                dir: PathBuf::from(super::DIR),
                reserve: PathBuf::from(super::RESERVE),
                meminfo: PathBuf::from(super::MEMINFO),
                trimmed: PathBuf::from(super::TRIMMED),
                metadata: super::METADATA.to_string(),
                userdata: None,
                sysfs: None,
            }
        }

        fn sysfs(&mut self, name: &str) -> io::Result<PathBuf> {
            let dir = match &self.sysfs {
                Some(dir) => dir.clone(),
                None => {
                    let dir = ext4_sysfs_dir(&self.dir)?;
                    self.sysfs = Some(dir.clone());
                    dir
                }
            };
            let path = dir.join(name);
            if !path.exists() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "{} is missing: the kernel does not follow the host's space",
                        path.display()
                    ),
                ));
            }
            Ok(path)
        }
    }

    impl DataVolume for SystemVolume {
        fn space(&mut self) -> io::Result<FsSpace> {
            Ok(FsSpace {
                used_bytes: read_number(&self.sysfs(super::USED)?)?,
                free_bytes: read_number(&self.sysfs(super::FS_FREE)?)?,
                limit_bytes: read_number(&self.sysfs(super::USE_LIMIT)?)?,
            })
        }

        fn set_host_space(&mut self, space: &HostSpace) -> io::Result<()> {
            // The growth first, so the file system is ready to grow before the limit lets
            // Android see the volume's size; the limit last, since it turns the host's view on.
            write_number(&self.sysfs(super::GROW_STEP)?, space.grow_step_bytes)?;
            write_number(&self.sysfs(super::GROW_BELOW)?, space.grow_below_bytes)?;
            write_number(&self.sysfs(super::HOST_VOLUME)?, space.volume_bytes)?;
            write_number(&self.sysfs(super::USE_LIMIT)?, space.limit_bytes)
        }

        fn reserve_bytes(&mut self) -> io::Result<u64> {
            match std::fs::metadata(&self.reserve) {
                Ok(meta) => Ok(meta.blocks() * 512),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
                Err(e) => Err(e),
            }
        }

        fn remove_reserve(&mut self) -> io::Result<()> {
            // Its blocks are freed and discarded (/data is mounted with discard).
            match std::fs::remove_file(&self.reserve) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        }

        fn unwritten_bytes(&mut self) -> u64 {
            std::fs::read_to_string(&self.meminfo)
                .map(|text| super::unwritten_from_meminfo(&text))
                .unwrap_or(0)
        }

        fn metadata_used_bytes(&mut self) -> io::Result<u64> {
            statfs_used(&self.metadata)
        }

        fn unwritten_metadata_bytes(&mut self) -> io::Result<u64> {
            use crate::ext4_groups::system::{Device, USERDATA};
            match self
                .userdata
                .get_or_insert_with(|| Device::from_init(USERDATA))
            {
                Ok(device) => {
                    crate::ext4_groups::device_unwritten_bytes(device).map_err(io::Error::other)
                }
                Err(e) => Err(io::Error::new(e.kind(), e.to_string())),
            }
        }

        fn uncounted_bytes(&mut self) -> io::Result<u64> {
            read_number(&self.sysfs(super::UNCOUNTED)?)
        }

        fn trim(&mut self, fs: FileSystem) -> io::Result<u64> {
            let file = match fs {
                // Any file on /data the daemon may open: the record of the last trim.
                FileSystem::Data => OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .mode(0o600)
                    .custom_flags(libc::O_CLOEXEC)
                    .open(&self.trimmed)?,
                FileSystem::Metadata => OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
                    .open(&self.metadata)?,
            };
            fitrim(&file)
        }

        fn trimmed_build(&mut self) -> Option<String> {
            std::fs::read_to_string(&self.trimmed)
                .ok()
                .map(|text| text.trim().to_string())
                .filter(|text| !text.is_empty())
        }

        fn record_trimmed(&mut self, build: &str) -> io::Result<()> {
            std::fs::write(&self.trimmed, build)
        }

        fn arm_free_watch(&mut self, below: u64) -> io::Result<()> {
            write_number(&self.sysfs(super::FREE_WATCH)?, below)
        }
    }

    /// The ext4 folder in `/sys/fs/ext4` of the file system that holds `on`: ext4 names it after
    /// the block device, which `/sys/dev/block/<major>:<minor>` links to.
    pub fn ext4_sysfs_dir(on: &Path) -> io::Result<PathBuf> {
        let dev = std::fs::metadata(on)?.dev();
        let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
        let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
        let link = std::fs::read_link(format!("/sys/dev/block/{major}:{minor}"))?;
        let name = link
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no device name"))?;
        Ok(Path::new(super::SYSFS_EXT4).join(name))
    }

    /// The free space watch of the ext4 file system that holds `on`.
    pub fn free_watch_path(on: &Path) -> io::Result<PathBuf> {
        let path = ext4_sysfs_dir(on)?.join(super::FREE_WATCH);
        if !path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "{} is missing: the kernel has no free space watch",
                    path.display()
                ),
            ));
        }
        Ok(path)
    }

    /// Waits on `/data`'s free space watch: the kernel notifies it once an allocation leaves
    /// less free than it was set to, and the thread sleeps in `poll` until then.
    pub struct FreeWatch(File);

    impl FreeWatch {
        /// Opens the watch at `path` and reads it once, so only a notification after this
        /// counts.
        pub fn open(path: &Path) -> io::Result<FreeWatch> {
            let watch = FreeWatch(open_sysfs(path, false)?);
            watch.take()?;
            Ok(watch)
        }

        /// Reads the file from its start, which tells sysfs the notification so far is seen.
        fn take(&self) -> io::Result<()> {
            let mut buf = [0u8; 32];
            // SAFETY: an open descriptor and a buffer of the length given.
            let read =
                unsafe { libc::pread(self.0.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
            if read < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        /// Returns once the kernel has notified the watch, and takes the notification: one
        /// that comes after the read is waited for by the next call.
        pub fn wait(&self) -> io::Result<()> {
            let mut fd = libc::pollfd {
                fd: self.0.as_raw_fd(),
                events: libc::POLLPRI | libc::POLLERR,
                revents: 0,
            };
            loop {
                // SAFETY: one pollfd, no timeout: the thread sleeps until the kernel notifies.
                let ready = unsafe { libc::poll(&mut fd, 1, -1) };
                if ready > 0 {
                    break;
                }
                let error = io::Error::last_os_error();
                if ready < 0 && error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
            self.take()
        }
    }
}
