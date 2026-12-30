//! What `/data` was before an update, while its partition still holds it.
//!
//! After an update Android lays dm-bow under `/data`'s ext4 until the update is known to start
//! (`checkpoint=block` in fstab.dsa). dm-bow puts what a block was into a free block before it changes,
//! and notes where in the partition's first block, with the ext4's own first block moved elsewhere. When
//! the update does not start, those notes are there at the next one, and `vdc checkpoint
//! restoreCheckpoint`, which fs_mgr runs as it mounts `/data`, puts everything back.
//!
//! Until then the partition is no ext4 to work on. e2fsck finds no superblock at its place, opens a
//! backup, and replays the journal of the update over blocks of which nobody keeps what they were; it also
//! writes to the superblock's place, which is in the middle of the notes. So whoever works on the partition
//! before it is mounted asks here first, and leaves it alone.

/// The first bytes of dm-bow's notes: its own magic, and the one vold gives them while it puts blocks
/// back, which goes on from there after a stop.
const NOTES: [[u8; 4]; 2] = [*b"BOW\0", *b"WOB\0"];

/// The property that has init replay `/data`'s journal (dsa-data-disk.rc): it names the service, and
/// is not set while the partition holds what `/data` was, or when that could not be found out. fs_mgr
/// replays the journal then, after vold.
pub const JOURNAL_PROPERTY: &str = "vendor.dsa.data_journal";
/// The service that replays the journal.
pub const JOURNAL_SERVICE: &str = "dsa_data_journal";

/// Whether a partition that begins with `head` holds what `/data` was before an update.
pub fn is_held(head: &[u8]) -> bool {
    NOTES.iter().any(|notes| head.starts_with(notes))
}
