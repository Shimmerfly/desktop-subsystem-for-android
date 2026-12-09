//! The guest's half of disk space that follows the host: `/data` as large as the host volume
//! that holds the guest's disk, and its free space what that volume has free.
//!
//! The host grows the guest's disk and `/data`'s partition to the size of its volume before the
//! VM starts. The daemon does the rest, as the host says:
//! - `GuestDiskSpaceQuery`: it answers with `GuestDiskSpace`, how `/data` stands: its size and
//!   free space (statfs), what the reserve file holds, the data written but not yet on the
//!   disk (`Dirty` and `Writeback` in `/proc/meminfo`), which takes room on the host once it
//!   lands, and the blocks in use on `/data` and `/metadata`, less the reserve file's and the
//!   inode tables ext4 never wrote ([`used_bytes`], [`crate::ext4_groups`]): what the host's
//!   disk file must hold at least, which the host compares the file with after Android stops.
//!   The daemon also reports without being asked when it wrote to the host's volume outside
//!   `/data` ([`DataDisk::tell_host`]).
//! - Once for each build, at the host's first message of the boot, it trims both file systems
//!   ([`trim_once`]). `discard` gives the host back each block freed while it is mounted, but
//!   not what was freed before: on a disk from a build without `discard`, or one whose file was
//!   not sparse yet, the blocks freed then still hold old data in the host's file, and neither
//!   a discard nor the host's compaction reaches them. `FITRIM` discards every free block.
//!   Blocks that the reserve file was allocated over keep their old data too, since an
//!   allocation writes nothing, so the first trim on a disk also frees the reserve piece by
//!   piece and allocates it again, and the freed pieces are discarded.
//! - `GuestDiskReserve`: it grows `/data` online to its partition when the file system is
//!   smaller (`EXT4_IOC_RESIZE_FS`, never smaller), and sizes the reserve file to what the host
//!   says. The reserve file ([`RESERVE`]) is allocated with `fallocate` and never written, so
//!   it takes free space from `/data` (apps see the host volume's free space) but nothing from
//!   the host's disk file. A growth also grows the reserve by as much, so what apps see free
//!   does not jump before the host has sized the reserve for the larger `/data`; the daemon
//!   then reports again, and the host answers with the reserve for it.
//!
//! - Android's own writes take the same room from `/data` and from the host volume, so they
//!   need no new reserve while the host's last word on its free space holds. A host program
//!   that keeps a file open while it grows is seen late by the host's volume watch, so the
//!   guest asks before its own writes go far on an old word: after each message it arms the
//!   kernel's free space watch on `/data` ([`FREE_WATCH`]) at [`free_watch_level`], a step
//!   ([`FREE_STEP`]) below the free space it told the host of (or has then, when it sent no
//!   answer), and when the kernel says an allocation
//!   went below it, the daemon tells the host how `/data` stands ([`DataDisk::tell_host`]); the
//!   host answers with the reserve for its volume as it is then. Nothing wakes until Android's
//!   writes have taken that step, so a guest that dozes and writes nothing wakes nothing.
//!
//! The work runs on a thread of its own, since a growth or a large allocation can take a moment
//! and the router must not wait. The file system calls are behind [`DataVolume`], so the rules
//! here run and are tested off Android.

use crate::to_host::ToHost;
use std::io;
use std::sync::mpsc::{self, Sender};
use std::sync::Mutex;

use dsa_protocol::control::envelope::Body;
use dsa_protocol::control::{Envelope, GuestDiskReserve, GuestDiskSpace};

/// The daemon's folder on `/data` for this, which `dsa-channeld.rc` makes, as the system user.
pub const DIR: &str = "/data/vendor/dsa/disk";
/// The reserve file.
pub const RESERVE: &str = "/data/vendor/dsa/disk/reserve";
/// What the kernel says of the memory, where the unwritten data is.
pub const MEMINFO: &str = "/proc/meminfo";
/// The build whose boot last trimmed the disk ([`trim_once`]).
pub const TRIMMED: &str = "/data/vendor/dsa/disk/trimmed";
/// The other file system on the guest's disk, mounted with `discard` and `minixdf` like `/data`.
pub const METADATA: &str = "/metadata";
/// The kernel's free space watch, a file in `/sys/fs/ext4/<device>/` (DSA's kernel adds it): a
/// byte count written there is notified once, as `POLLPRI`, by the first allocation that
/// leaves less free, and then cleared.
pub const FREE_WATCH: &str = "free_watch";
/// How much of `/data`'s free space Android's own writes take before the guest asks the host
/// again. It is the host's own step for its volume, and less than the margin the host keeps
/// (512 MiB), so what a host program took unseen since the last answer is found before
/// Android's writes could reach it.
pub const FREE_STEP: u64 = 256 << 20;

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

/// How `/data` stands, as its file system says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FsStat {
    /// The file system's size.
    pub total_bytes: u64,
    /// Its free space no write has claimed yet.
    pub free_bytes: u64,
    /// Its block size.
    pub block_bytes: u64,
}

/// The file system calls on `/data` the daemon makes.
pub trait DataVolume: Send + 'static {
    /// How `/data` stands now.
    fn stat(&mut self) -> io::Result<FsStat>;
    /// What the reserve file holds now (zero when there is none).
    fn reserve_bytes(&mut self) -> io::Result<u64>;
    /// Makes the reserve file hold `bytes`, or as much of it as `/data` has free, and returns
    /// what it holds afterwards.
    fn set_reserve(&mut self, bytes: u64) -> io::Result<u64>;
    /// Grows `/data` online to `blocks` blocks.
    fn grow(&mut self, blocks: u64) -> io::Result<()>;
    /// The data written that is not on the disk yet.
    fn unwritten_bytes(&mut self) -> u64;
    /// The blocks in use on `/metadata` (statfs; mounted with `minixdf`, so its own metadata
    /// counts).
    fn metadata_used_bytes(&mut self) -> io::Result<u64>;
    /// The blocks of `/data` its file system counts as in use but never wrote: the inode
    /// tables past each group's used inodes and the bitmaps of groups never used
    /// ([`crate::ext4_groups::unwritten_bytes`]). The host's disk file holds nothing for them.
    fn unwritten_metadata_bytes(&mut self) -> io::Result<u64>;
    /// Discards every free block of `fs` (`FITRIM`) and returns the bytes the kernel trimmed.
    fn trim(&mut self, fs: FileSystem) -> io::Result<u64>;
    /// Frees the reserve file piece by piece and allocates each piece again at once, so the
    /// blocks it was allocated over are discarded, and returns the bytes it holds afterwards.
    fn relay_reserve(&mut self) -> io::Result<u64>;
    /// The build whose boot last trimmed the disk, `None` when no boot has.
    fn trimmed_build(&mut self) -> Option<String>;
    /// Records that `build`'s boot trimmed the disk.
    fn record_trimmed(&mut self, build: &str) -> io::Result<()>;
    /// Sets the kernel's free space watch on `/data` to `below` bytes (zero clears it).
    fn arm_free_watch(&mut self, below: u64) -> io::Result<()>;
}

/// Where the free space watch goes for `/data` with `free_bytes` free: a step below it, or
/// half of it once less than two steps are free, so the guest still asks before the last of
/// it goes. Zero (no watch) when nothing is free.
pub fn free_watch_level(free_bytes: u64) -> u64 {
    free_bytes - FREE_STEP.min(free_bytes / 2)
}

/// Arms the free space watch for `/data` as it stands now, and returns the level.
pub fn arm_free_watch(volume: &mut dyn DataVolume) -> io::Result<u64> {
    let free_bytes = volume.stat()?.free_bytes;
    arm_free_watch_for(volume, free_bytes)
}

/// Arms the free space watch for `/data` with `free_bytes` free, the free space the host was
/// last told of, and returns the level.
pub fn arm_free_watch_for(volume: &mut dyn DataVolume, free_bytes: u64) -> io::Result<u64> {
    let level = free_watch_level(free_bytes);
    volume.arm_free_watch(level)?;
    Ok(level)
}

/// The blocks the guest's disk holds, for `/data` as `stat` gives it, holding `reserve`, with
/// `unwritten` bytes of its own metadata never written, and `/metadata` using `metadata`.
/// `/data` is mounted with `minixdf`, so its size counts every block, its own metadata too,
/// and in use is what is not free. Two kinds of block in use are never written, so the host's
/// file holds nothing for them: the reserve file's, allocated and never written, and the
/// uninitialized part of the file system's inode tables and bitmaps.
pub fn used_bytes(stat: &FsStat, reserve: u64, unwritten: u64, metadata: u64) -> u64 {
    stat.total_bytes
        .saturating_sub(stat.free_bytes)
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
    match volume.stat() {
        Err(e) => GuestDiskSpace {
            error: format!("/data could not be read: {e}"),
            ..GuestDiskSpace::default()
        },
        Ok(stat) => {
            let reserve = match volume.reserve_bytes() {
                Ok(reserve) => reserve,
                Err(e) => {
                    return GuestDiskSpace {
                        error: format!("the reserve file on /data could not be read: {e}"),
                        ..GuestDiskSpace::default()
                    }
                }
            };
            // /metadata is a 64 MiB partition; one that cannot be read counts as wholly used,
            // so the host never takes the disk file for fuller than it is.
            let metadata = volume
                .metadata_used_bytes()
                .unwrap_or(METADATA_PARTITION_BYTES);
            // Descriptors that cannot be read take nothing off: the host then takes the disk
            // file for fuller than it may be, never for emptier.
            let unwritten = volume.unwritten_metadata_bytes().unwrap_or(0);
            GuestDiskSpace {
                total_bytes: stat.total_bytes,
                free_bytes: stat.free_bytes,
                reserve_bytes: reserve,
                unwritten_bytes: volume.unwritten_bytes(),
                error: String::new(),
                used_bytes: used_bytes(&stat, reserve, unwritten, metadata),
            }
        }
    }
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
/// and says whether it did. `/data` and `/metadata` are trimmed; the first trim on a disk
/// (none recorded) also lays the reserve file anew, after the trim, so it is allocated over
/// blocks that are discarded. The build is recorded once `/data` is trimmed (and the reserve
/// laid anew when it had to be), so a failed trim is tried again at the next boot.
pub fn trim_once(volume: &mut dyn DataVolume, build: &str, log: &dyn Fn(&str)) -> bool {
    if build.is_empty() {
        log("disk: the build is not known, so the disk is not trimmed this boot");
        return false;
    }
    let last = volume.trimmed_build();
    if last.as_deref() == Some(build) {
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
    if last.is_none() {
        match volume.relay_reserve() {
            Ok(held) => log(&format!(
                "disk: the reserve file's {} MiB was laid anew over discarded blocks",
                held >> 20
            )),
            Err(e) => {
                log(&format!(
                    "disk: the reserve file could not be laid anew: {e}"
                ));
                done = false;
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

/// Acts on the host's `GuestDiskReserve`. Returns whether `/data` grew, after which the host is
/// told again how it stands. `failed_growth` holds the size a growth last failed at, which is
/// not tried again in this boot.
pub fn apply(
    volume: &mut dyn DataVolume,
    wanted: &GuestDiskReserve,
    failed_growth: &mut Option<u64>,
    log: &dyn Fn(&str),
) -> bool {
    let mut reserve = wanted.reserve_bytes;
    let mut grew = false;
    if wanted.data_partition_bytes > 0 {
        match volume.stat() {
            Ok(before) if before.block_bytes > 0 => {
                let blocks = wanted.data_partition_bytes / before.block_bytes;
                let have = before.total_bytes / before.block_bytes;
                if blocks > have && *failed_growth != Some(blocks) {
                    // Holds back what the growth adds, so apps see no more free space until
                    // the host has sized the reserve for the larger /data.
                    let held = volume.reserve_bytes().unwrap_or(0);
                    let added = (blocks - have) * before.block_bytes;
                    if let Err(e) = volume.set_reserve(held.saturating_add(added)) {
                        log(&format!(
                            "disk: the reserve could not be grown before /data grows: {e}"
                        ));
                    }
                    match volume.grow(blocks) {
                        Ok(()) => {
                            log(&format!(
                                "disk: /data grew from {} to {} MiB",
                                before.total_bytes >> 20,
                                (blocks * before.block_bytes) >> 20
                            ));
                            reserve = reserve.saturating_add(added);
                            grew = true;
                        }
                        Err(e) => {
                            log(&format!(
                                "disk: /data could not grow to {} MiB, and keeps {} MiB: {e}",
                                (blocks * before.block_bytes) >> 20,
                                before.total_bytes >> 20
                            ));
                            *failed_growth = Some(blocks);
                        }
                    }
                }
            }
            Ok(_) => {}
            Err(e) => log(&format!("disk: /data could not be read: {e}")),
        }
    }
    match volume.set_reserve(reserve) {
        Ok(held) if held < reserve => log(&format!(
            "disk: the reserve holds {} of {} MiB, all /data has free",
            held >> 20,
            reserve >> 20
        )),
        Ok(_) => {}
        Err(e) => log(&format!("disk: the reserve could not be set: {e}")),
    }
    grew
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
                let mut failed_growth = None;
                let mut trim = Some(build);
                let mut watch_failed = false;
                let send = |space: GuestDiskSpace| {
                    let _ = to_host.send(dsa_protocol::encode(&Envelope {
                        body: Some(Body::GuestDiskSpace(space)),
                    }));
                };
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
                    let told = match body {
                        Body::GuestDiskSpaceQuery(_) => Some(report(volume.as_mut())),
                        Body::GuestDiskReserve(wanted)
                            if apply(volume.as_mut(), &wanted, &mut failed_growth, &log) =>
                        {
                            Some(report(volume.as_mut()))
                        }
                        _ => None,
                    };
                    // The host's word is fresh: Android's writes may take a step of the free
                    // space it leaves before the host is asked again. The step counts from the
                    // free space the host is told of, so what Android writes while the answer
                    // is made counts toward it; a second statfs would start the step after
                    // those writes. The watch is set before the answer goes, so it is in place
                    // by the time the host acts on it.
                    let armed = match told.as_ref().filter(|space| space.error.is_empty()) {
                        Some(space) => arm_free_watch_for(volume.as_mut(), space.free_bytes),
                        None => arm_free_watch(volume.as_mut()),
                    };
                    if let Some(space) = told {
                        send(space);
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
    /// volume past `/data` (zram's backing disk), so the volume has less free than the reserve
    /// was sized for, and no event on the host says so; or Android's own writes took a step of
    /// the free space the host last gave it ([`FREE_WATCH`]), and the host's word may be old.
    pub fn tell_host(&self) {
        let _ = self
            .work
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(Body::GuestDiskSpaceQuery(Default::default()));
    }

    /// Takes the host's message `body` when it is one about the disk, and says whether it was.
    pub fn handle(&self, body: &Body) -> bool {
        if !matches!(
            body,
            Body::GuestDiskSpaceQuery(_) | Body::GuestDiskReserve(_)
        ) {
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

/// `/data` itself, through the reserve file in [`DIR`].
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod system {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::os::unix::io::AsRawFd;
    use std::path::{Path, PathBuf};

    use super::{DataVolume, FileSystem, FsStat};

    /// `EXT4_IOC_RESIZE_FS`, `_IOW('f', 16, __u64)`: grows a mounted ext4 to a block count.
    pub const EXT4_IOC_RESIZE_FS: u32 = 0x4008_6610;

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

    /// The reserve file is allocated in pieces of this, so one that cannot be had whole still
    /// holds what `/data` has free.
    const PIECE: u64 = 1 << 30;

    /// The reserve file is laid anew in pieces of this: while one piece is freed and not yet
    /// allocated again, apps see that much more free than the host has, which stays inside
    /// the margin the host keeps (512 MiB).
    const RELAY_PIECE: u64 = 256 << 20;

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
        crate::app_cgroups::system::with_capability(
            crate::app_cgroups::system::CAP_SYS_ADMIN,
            || {
                // SAFETY: an open descriptor and a pointer to a fstrim_range the kernel
                // updates.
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
            },
        )??;
        Ok(range.len)
    }

    /// `/data`, with the reserve file at `reserve`, the memory statistics at `meminfo`, the
    /// record of the last trim at `trimmed`, and the other file system on the disk at
    /// `metadata`.
    pub struct SystemVolume {
        pub reserve: PathBuf,
        pub meminfo: PathBuf,
        pub trimmed: PathBuf,
        pub metadata: String,
        /// `/data`'s partition, read only, through the descriptor init opens for the daemon
        /// (`file /dev/block/by-name/userdata r` in `dsa-channeld.rc`): the daemon may not open
        /// the device itself. Taken from init once, at the first report.
        pub userdata: Option<io::Result<crate::ext4_groups::system::Device>>,
        /// `/data`'s free space watch, found at the first arming ([`free_watch_path`]).
        pub free_watch: Option<PathBuf>,
    }

    impl SystemVolume {
        /// The running system's `/data`.
        pub fn of_system() -> SystemVolume {
            SystemVolume {
                reserve: PathBuf::from(super::RESERVE),
                meminfo: PathBuf::from(super::MEMINFO),
                trimmed: PathBuf::from(super::TRIMMED),
                metadata: super::METADATA.to_string(),
                userdata: None,
                free_watch: None,
            }
        }

        fn open(&self) -> io::Result<File> {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_CLOEXEC)
                .open(&self.reserve)
        }
    }

    impl DataVolume for SystemVolume {
        fn stat(&mut self) -> io::Result<FsStat> {
            let file = self.open()?;
            let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
            // SAFETY: an open descriptor and a statfs buffer.
            if unsafe { libc::fstatfs(file.as_raw_fd(), &mut stat) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let block = stat.f_bsize as u64;
            Ok(FsStat {
                total_bytes: (stat.f_blocks as u64).saturating_mul(block),
                free_bytes: (stat.f_bfree as u64).saturating_mul(block),
                block_bytes: block,
            })
        }

        fn reserve_bytes(&mut self) -> io::Result<u64> {
            match std::fs::metadata(&self.reserve) {
                Ok(meta) => Ok(meta.blocks() * 512),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
                Err(e) => Err(e),
            }
        }

        fn set_reserve(&mut self, bytes: u64) -> io::Result<u64> {
            let file = self.open()?;
            let len = file.metadata()?.len();
            if bytes < len {
                // Freed blocks are discarded (/data is mounted with discard).
                file.set_len(bytes)?;
            } else {
                let mut at = len;
                while at < bytes {
                    let piece = (bytes - at).min(PIECE);
                    // SAFETY: an open descriptor; mode 0 allocates the range and grows the
                    // file over it, without writing.
                    let done = unsafe {
                        libc::fallocate(
                            file.as_raw_fd(),
                            0,
                            at as libc::off_t,
                            piece as libc::off_t,
                        )
                    };
                    if done != 0 {
                        let error = io::Error::last_os_error();
                        if error.raw_os_error() == Some(libc::ENOSPC) {
                            break;
                        }
                        return Err(error);
                    }
                    at += piece;
                }
            }
            Ok(file.metadata()?.blocks() * 512)
        }

        fn grow(&mut self, blocks: u64) -> io::Result<()> {
            let file = self.open()?;
            let count: u64 = blocks;
            // SAFETY: an open descriptor on /data and a pointer to the new block count.
            let done = unsafe {
                libc::ioctl(
                    file.as_raw_fd(),
                    EXT4_IOC_RESIZE_FS as _,
                    &count as *const u64,
                )
            };
            if done != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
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

        fn trim(&mut self, fs: FileSystem) -> io::Result<u64> {
            let file = match fs {
                // Any file on /data: the reserve file, which the daemon may open.
                FileSystem::Data => self.open()?,
                FileSystem::Metadata => OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
                    .open(&self.metadata)?,
            };
            fitrim(&file)
        }

        fn relay_reserve(&mut self) -> io::Result<u64> {
            let file = self.open()?;
            let len = file.metadata()?.len();
            let mut at = 0;
            while at < len {
                let piece = (len - at).min(RELAY_PIECE);
                // SAFETY: an open descriptor; the range is inside the file, whose size stays.
                let punched = unsafe {
                    libc::fallocate(
                        file.as_raw_fd(),
                        libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
                        at as libc::off_t,
                        piece as libc::off_t,
                    )
                };
                if punched != 0 {
                    return Err(io::Error::last_os_error());
                }
                // The freed blocks are discarded once the journal commits them, and are not
                // given out again before: the piece is allocated over other free blocks,
                // which the trim before this has discarded.
                // SAFETY: as above; allocates the range again without writing.
                let allocated = unsafe {
                    libc::fallocate(
                        file.as_raw_fd(),
                        libc::FALLOC_FL_KEEP_SIZE,
                        at as libc::off_t,
                        piece as libc::off_t,
                    )
                };
                if allocated != 0 {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() == Some(libc::ENOSPC) {
                        // The reserve holds less; its next report says so and the host sends
                        // the reserve for it again.
                        break;
                    }
                    return Err(error);
                }
                at += piece;
            }
            Ok(file.metadata()?.blocks() * 512)
        }

        fn trimmed_build(&mut self) -> Option<String> {
            std::fs::read_to_string(&self.trimmed)
                .ok()
                .map(|text| text.trim().to_string())
        }

        fn record_trimmed(&mut self, build: &str) -> io::Result<()> {
            std::fs::write(&self.trimmed, build)
        }

        fn arm_free_watch(&mut self, below: u64) -> io::Result<()> {
            let path = match &self.free_watch {
                Some(path) => path.clone(),
                None => {
                    let folder = self.reserve.parent().unwrap_or(&self.reserve);
                    let path = free_watch_path(folder)?;
                    self.free_watch = Some(path.clone());
                    path
                }
            };
            std::fs::write(path, below.to_string())
        }
    }

    /// The free space watch of the ext4 file system that holds `on`: ext4 names its folder in
    /// `/sys/fs/ext4` after the block device, which `/sys/dev/block/<major>:<minor>` links to.
    pub fn free_watch_path(on: &Path) -> io::Result<PathBuf> {
        let dev = std::fs::metadata(on)?.dev();
        let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
        let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
        let link = std::fs::read_link(format!("/sys/dev/block/{major}:{minor}"))?;
        let name = link
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no device name"))?;
        let path = Path::new("/sys/fs/ext4").join(name).join(super::FREE_WATCH);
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
            let watch = FreeWatch(
                OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_CLOEXEC)
                    .open(path)?,
            );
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
