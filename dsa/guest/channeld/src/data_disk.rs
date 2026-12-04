//! The guest's half of disk space that follows the host: `/data` as large as the host volume
//! that holds the guest's disk, and its free space what that volume has free.
//!
//! The host grows the guest's disk and `/data`'s partition to the size of its volume before the
//! VM starts. The daemon does the rest, as the host says:
//! - `GuestDiskSpaceQuery`: it answers with `GuestDiskSpace`, how `/data` stands: its size and
//!   free space (statfs), what the reserve file holds, and the data written but not yet on the
//!   disk (`Dirty` and `Writeback` in `/proc/meminfo`), which takes room on the host once it
//!   lands.
//! - `GuestDiskReserve`: it grows `/data` online to its partition when the file system is
//!   smaller (`EXT4_IOC_RESIZE_FS`, never smaller), and sizes the reserve file to what the host
//!   says. The reserve file ([`RESERVE`]) is allocated with `fallocate` and never written, so
//!   it takes free space from `/data` (apps see the host volume's free space) but nothing from
//!   the host's disk file. A growth also grows the reserve by as much, so what apps see free
//!   does not jump before the host has sized the reserve for the larger `/data`; the daemon
//!   then reports again, and the host answers with the reserve for it.
//!
//! The work runs on a thread of its own, since a growth or a large allocation can take a moment
//! and the router must not wait. The file system calls are behind [`DataVolume`], so the rules
//! here run and are tested off Android.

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
            let reserve = volume.reserve_bytes().unwrap_or(0);
            GuestDiskSpace {
                total_bytes: stat.total_bytes,
                free_bytes: stat.free_bytes,
                reserve_bytes: reserve,
                unwritten_bytes: volume.unwritten_bytes(),
                error: String::new(),
            }
        }
    }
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
    /// log lines to `log`.
    pub fn new(
        mut volume: Box<dyn DataVolume>,
        to_host: Sender<Vec<u8>>,
        log: fn(&str),
    ) -> DataDisk {
        let (work, jobs) = mpsc::channel::<Body>();
        let spawned = std::thread::Builder::new()
            .name("data-disk".into())
            .spawn(move || {
                let mut failed_growth = None;
                let send = |space: GuestDiskSpace| {
                    let _ = to_host.send(dsa_protocol::encode(&Envelope {
                        body: Some(Body::GuestDiskSpace(space)),
                    }));
                };
                for body in jobs {
                    match body {
                        Body::GuestDiskSpaceQuery(_) => send(report(volume.as_mut())),
                        Body::GuestDiskReserve(wanted) => {
                            if apply(volume.as_mut(), &wanted, &mut failed_growth, &log) {
                                send(report(volume.as_mut()));
                            }
                        }
                        _ => {}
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
    use std::path::PathBuf;

    use super::{DataVolume, FsStat};

    /// `EXT4_IOC_RESIZE_FS`, `_IOW('f', 16, __u64)`: grows a mounted ext4 to a block count.
    pub const EXT4_IOC_RESIZE_FS: u32 = 0x4008_6610;

    /// The reserve file is allocated in pieces of this, so one that cannot be had whole still
    /// holds what `/data` has free.
    const PIECE: u64 = 1 << 30;

    /// `/data`, with the reserve file at `reserve` and the memory statistics at `meminfo`.
    pub struct SystemVolume {
        pub reserve: PathBuf,
        pub meminfo: PathBuf,
    }

    impl SystemVolume {
        /// The running system's `/data`.
        pub fn of_system() -> SystemVolume {
            SystemVolume {
                reserve: PathBuf::from(super::RESERVE),
                meminfo: PathBuf::from(super::MEMINFO),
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
    }
}
