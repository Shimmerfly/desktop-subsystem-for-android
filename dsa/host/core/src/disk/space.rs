//! Disk space as Android sees it, and the user's disk file kept to what Android uses.
//!
//! Disk is treated like memory: Android is shown no fixed limit, and the host's disk file holds
//! only what the guest writes.
//!
//! - **Size.** The user's disk is grown to the size of the host volume it is on, and its
//!   `userdata` partition with it ([`plan_data_disk`]). The guest's control daemon then grows
//!   `/data` to the partition, online. So `/data` is as large as the host volume.
//! - **Free space.** `/data` is as large as the volume, but the volume also holds the host's
//!   own files. The guest is kept from writing more than the volume has free by a reserve file
//!   on `/data`, which the daemon sizes as the host says ([`reserve_bytes`]): it holds the part
//!   of `/data`'s free space the host volume does not have. Apps then see as free what the host
//!   volume has free, less [`HOST_MARGIN`], and Android's own low storage handling starts
//!   before the volume is full. The reserve file is allocated but never written, so it takes
//!   no room in the host's disk file.
//! - **When to ask.** The guest's own writes take the same room from `/data` and from the
//!   host volume, so they need no new reserve. Only what else changes on the volume does: the
//!   host watches its free space and asks the guest how `/data` stands when it has moved
//!   ([`SpaceFollower`]), then sends the reserve for the answer.
//! - **The disk file.** The guest discards what it frees, and on a host that lets the disk
//!   file stay sparse the discard frees the file's space at once. Blocks freed before the
//!   discards (an older disk) are discarded by the guest's trim, once for each build. What is
//!   left (blocks the discard could not free, or every block on a host without sparse disk
//!   files) is given back by compacting the file after the VM stops, when it holds much more
//!   than the guest reports it uses ([`compact_decision`]).
//!
//! The rules are here, once; a host supplies the volume's numbers and runs the disk calls.

use std::time::{Duration, Instant};

/// One mebibyte.
pub const MIB: u64 = 1 << 20;
/// One gibibyte.
pub const GIB: u64 = 1 << 30;

/// What the user's disk holds besides `/data`'s partition: the partition tables at both ends,
/// `misc` (1 MiB) and `metadata` (64 MiB), each aligned to 1 MiB, rounded up.
pub const DATA_DISK_OVERHEAD: u64 = 68 * MIB;

/// The largest disk `/data` is grown to. Android makes `/data`'s ext4 without the 64-bit
/// feature, which holds at most 2^32 blocks of 4 KiB (16 TiB), so a larger volume is shown as
/// this size.
pub const LARGEST_DATA_DISK: u64 = (16 << 40) - GIB;

/// How much of the host volume's free space the guest may never take, so the guest's writes
/// stop (with Android's "storage full", not a disk error) before the volume is full, and the
/// host keeps room for what it writes between two looks at its free space.
pub const HOST_MARGIN: u64 = 512 * MIB;

/// The reserve is sized in steps of this, rounded up, so it changes only when the host volume
/// moves by at least this much.
pub const RESERVE_STEP: u64 = 64 * MIB;

/// How far the host volume's free space may move before the host asks the guest again.
pub const FOLLOW_STEP: u64 = 256 * MIB;

/// The shortest time between two questions to the guest.
pub const FOLLOW_INTERVAL: Duration = Duration::from_secs(5);

/// The longest time between two questions to the guest, however still the volume stands, so a
/// reserve that went wrong is put right within this time.
pub const FOLLOW_REFRESH: Duration = Duration::from_secs(600);

/// How long a question the guest has not answered stands before it is asked again.
pub const FOLLOW_UNANSWERED: Duration = Duration::from_secs(60);

/// How much more than the guest uses the disk file may hold before it is compacted after the
/// VM stops.
pub const COMPACT_SLACK: u64 = 512 * MIB;

/// The host volume that holds the user's disk file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostVolume {
    /// The volume's size in bytes.
    pub total_bytes: u64,
    /// The bytes free on it now.
    pub free_bytes: u64,
}

/// What the host knows of the running guest's disk: the volume its file is on, and the size of
/// `/data`'s partition this boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskFacts {
    pub volume: HostVolume,
    /// `/data`'s partition, which the guest grows `/data` to; zero when not known.
    pub data_partition_bytes: u64,
}

/// How `/data` stands, as the guest's control daemon reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GuestSpace {
    /// The file system's size.
    pub total_bytes: u64,
    /// Its free space no write has claimed; the reserve file's space is not in it.
    pub free_bytes: u64,
    /// What the reserve file holds now.
    pub reserve_bytes: u64,
    /// Data written in the guest that is not on its disk yet.
    pub unwritten_bytes: u64,
    /// The ext4 blocks in use on `/data` and `/metadata`, the reserve file's left out, as the
    /// guest counts them: what the disk file must hold at least.
    pub used_bytes: u64,
}

/// The size the user's disk is grown to on a host volume of `volume_total` bytes: `/data`'s
/// partition as large as the volume, rounded up to whole mebibytes, and at most
/// [`LARGEST_DATA_DISK`].
pub fn target_disk_bytes(volume_total: u64) -> u64 {
    volume_total
        .saturating_add(DATA_DISK_OVERHEAD)
        .div_ceil(MIB)
        .saturating_mul(MIB)
        .min(LARGEST_DATA_DISK)
}

/// What to do with the user's disk before the VM starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataDiskPlan {
    /// Grow the disk to this many bytes. `None` keeps its size: a disk is never made smaller,
    /// since that would cut into the user's data.
    pub grow_to: Option<u64>,
    /// Fit the partition table to the disk's size: move the backup table to the end and grow
    /// `userdata` to fill the disk. Needed after a growth, and when the last fit was for
    /// another size (a growth whose table change did not finish, or a disk from an older DSA).
    pub fit_partitions: bool,
}

/// Plans the user's disk for a boot: a disk of `disk_bytes` whose partition table was last
/// fitted to `fitted_bytes` (`None` when it never was), on a host volume of `volume_total`
/// bytes. A disk made by an older DSA (64 GiB, never fitted) grows to the volume and keeps
/// every partition and the user's data where they are.
pub fn plan_data_disk(
    disk_bytes: u64,
    fitted_bytes: Option<u64>,
    volume_total: u64,
) -> DataDiskPlan {
    let target = target_disk_bytes(volume_total);
    let grow_to = (target > disk_bytes).then_some(target);
    let size = grow_to.unwrap_or(disk_bytes);
    DataDiskPlan {
        grow_to,
        fit_partitions: fitted_bytes != Some(size),
    }
}

/// The bytes the reserve file on `/data` must hold, for a guest reporting `guest` while the
/// host volume has `host_free` bytes free.
///
/// The guest may still write the host volume's free space, less [`HOST_MARGIN`] and less the
/// data the guest has written that is not on its disk yet (it lands on the volume soon). The
/// reserve holds the rest of `/data`'s free space, rounded up to [`RESERVE_STEP`], so apps see
/// free at most what the host volume can still take.
pub fn reserve_bytes(guest: &GuestSpace, host_free: u64) -> u64 {
    let host_room = host_free
        .saturating_sub(HOST_MARGIN)
        .saturating_sub(guest.unwritten_bytes);
    // What the guest could write if it held no reserve.
    let guest_room = guest.free_bytes.saturating_add(guest.reserve_bytes);
    let excess = guest_room.saturating_sub(host_room);
    excess
        .div_ceil(RESERVE_STEP)
        .saturating_mul(RESERVE_STEP)
        .min(guest_room)
}

/// Whether the guest must be sent `wanted` as its reserve when it holds `current`: always
/// when it must hold more, since then it may write what the host does not have, and when it
/// may hold less by at least [`RESERVE_STEP`], so the space comes back without a message for
/// every small move.
pub fn reserve_changed(current: u64, wanted: u64) -> bool {
    wanted > current || current - wanted >= RESERVE_STEP
}

/// Whether to compact the user's disk file after the VM stopped, and why, for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactDecision {
    pub compact: bool,
    pub why: String,
}

/// Whether the user's disk file, which holds `held_bytes` of the host volume, is worth
/// compacting after the VM stopped, when the guest last reported `guest` (`None` when it did
/// not report in that boot). `held_bytes` is what the file takes on the volume (a sparse
/// file's allocated size), not its length: the space given back is what counts, and a sparse
/// file's length holds ranges that take nothing. A file that holds more than
/// [`COMPACT_SLACK`] above what the guest uses is compacted; without a report it is, since
/// stops are rare and a compaction of a file with nothing to give back costs only a read of it.
pub fn compact_decision(held_bytes: u64, guest: Option<&GuestSpace>) -> CompactDecision {
    let mib = |bytes: u64| bytes >> 20;
    match guest {
        None => CompactDecision {
            compact: true,
            why: format!(
                "it holds {} MiB and Android did not say this boot how much it uses",
                mib(held_bytes)
            ),
        },
        Some(guest) => {
            let limit = guest.used_bytes.saturating_add(COMPACT_SLACK);
            CompactDecision {
                compact: held_bytes > limit,
                why: format!(
                    "it holds {} MiB and Android uses {} MiB; it is compacted when it holds \
                     more than {} MiB above that",
                    mib(held_bytes),
                    mib(guest.used_bytes),
                    mib(COMPACT_SLACK)
                ),
            }
        }
    }
}

/// When the host asks the guest how `/data` stands. The host looks at its volume often (a few
/// seconds apart); the guest is asked only when the volume's free space moved by at least
/// [`FOLLOW_STEP`] since the last answer, at most every [`FOLLOW_INTERVAL`], and at least every
/// [`FOLLOW_REFRESH`].
#[derive(Debug, Clone, Default)]
pub struct SpaceFollower {
    /// The host volume's free space when the guest last answered, and when that was.
    answered: Option<(u64, Instant)>,
    /// When the guest was last asked.
    asked: Option<Instant>,
}

impl SpaceFollower {
    pub fn new() -> SpaceFollower {
        SpaceFollower::default()
    }

    /// Forgets every answer, for a guest that connected anew: it is asked at the next look.
    pub fn reset(&mut self) {
        *self = SpaceFollower::default();
    }

    /// The host volume has `host_free` bytes free at `now`: whether to ask the guest now. When
    /// it says so, the question counts as asked.
    pub fn should_ask(&mut self, host_free: u64, now: Instant) -> bool {
        if let Some(asked) = self.asked {
            // A question still unanswered is asked again only after a while: a guest that
            // cannot answer is not asked every few seconds.
            let unanswered = self.answered.is_none_or(|(_, at)| at < asked);
            let wait = if unanswered {
                FOLLOW_UNANSWERED
            } else {
                FOLLOW_INTERVAL
            };
            if now.saturating_duration_since(asked) < wait {
                return false;
            }
        }
        let due = match self.answered {
            None => true,
            Some((free, at)) => {
                free.abs_diff(host_free) >= FOLLOW_STEP
                    || now.saturating_duration_since(at) >= FOLLOW_REFRESH
            }
        };
        if due {
            self.asked = Some(now);
        }
        due
    }

    /// The guest answered at `now`, while the host volume had `host_free` bytes free.
    pub fn answered(&mut self, host_free: u64, now: Instant) {
        self.answered = Some((host_free, now));
    }
}
