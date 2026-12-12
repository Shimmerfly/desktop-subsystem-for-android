//! What `/data`'s ext4 keeps for itself, group by group, and the inode tables the host's disk
//! file need not hold.
//!
//! `/data` is as large as the host volume (933 GiB on the owner's PC). Its inode tables take a
//! fixed share of that size: one inode for every 16 KiB of the file system (mke2fs's default
//! inode ratio) at 512 bytes each (Android's `-I 512`), so about 3.1% of the volume, 29 GiB of
//! 933 GiB, whether Android uses a hundred files or a million. ext4 leaves most of them uninitialized: a group's descriptor
//! says how many of its inodes were never used (`bg_itable_unused`), and the kernel and e2fsck
//! never read past that point. The blocks past it are written only to fill them with zeros:
//! by the kernel's lazy init thread after mount, or by an online resize for the groups it adds,
//! and then the group is marked `INODE_ZEROED`. Those zeros are what the host's disk file held.
//!
//! The guest no longer writes them: `/data` is mounted with `noinit_itable`, so the lazy init
//! thread zeroes nothing, and DSA's kernel leaves the tables of groups an online resize adds
//! uninitialized under that option. A disk whose tables were zeroed before has them given back
//! once, before `/data` is mounted ([`release_zeroed_tables`]): the blocks past each group's
//! used inodes are discarded, and the group
//! loses its `INODE_ZEROED` mark, which the mount option keeps from being zeroed again. A
//! discarded block reads back as zeros or as what it held before, which was zeros, and nothing
//! reads it anyway, so a failure at any point leaves the file system as it was.
//!
//! The same descriptors say which of the blocks ext4 counts as in use it never wrote
//! ([`unwritten_bytes`]): the inode table past each group's used inodes when the group is not
//! marked zeroed, and the bitmaps of groups whose bitmap is still uninitialized. The daemon
//! takes them out of the use it reports to the host, which compares it with what the disk file
//! holds.
//!
//! The layout comes from the superblock and the group descriptor blocks, as ext4 lays them out
//! on disk (little-endian). One without group descriptor checksums has no uninitialized groups
//! at all.
//!
//! The descriptor blocks are where the kernel looks for them (`descriptor_loc`): one after
//! another after the superblock, or with `meta_bg`, from block `s_first_meta_bg` on, each at the
//! start of the first group it describes. A disk made by an older DSA can have `meta_bg`: its
//! `/data` was made at 64 GiB, and when the guest grows it online to the host volume past the
//! descriptor blocks it has and those reserved for growth (`resize_inode`), the kernel turns it
//! into `meta_bg` to place the descriptors of the groups it adds. Its zeroed tables are the
//! largest of all, since every group the growth added had its table zeroed.

use std::io;

pub use dsa_ext4::{
    crc16, crc32c, Checksum, Group, Layout, BG_BLOCK_UNINIT, BG_INODE_UNINIT, BG_INODE_ZEROED,
    DESC_CHECKSUM, SUPERBLOCK_BYTES, SUPERBLOCK_OFFSET,
};
use dsa_ext4::{
    u16_at, u32_at, INCOMPAT_CSUM_SEED, MAGIC, RO_COMPAT_METADATA_CSUM, SB_CHECKSUM, SB_UUID,
};

/// Gives the superblock `sb` the UUID `uuid`, and with `metadata_csum` its checksum for it.
/// A file system whose metadata checksums are seeded from the UUID (`metadata_csum` without
/// `metadata_csum_seed`) is refused: every checksum in it would change.
pub fn set_superblock_uuid(sb: &mut [u8], uuid: [u8; 16]) -> Result<(), String> {
    if sb.len() < SUPERBLOCK_BYTES || u16_at(sb, 0x38) != MAGIC {
        return Err("there is no ext4 superblock here".into());
    }
    let csum = u32_at(sb, 0x64) & RO_COMPAT_METADATA_CSUM != 0;
    if csum && u32_at(sb, 0x60) & INCOMPAT_CSUM_SEED == 0 {
        return Err("its metadata checksums are seeded from its UUID".into());
    }
    sb[SB_UUID..SB_UUID + 16].copy_from_slice(&uuid);
    if csum {
        let sum = crc32c(!0, &sb[..SB_CHECKSUM]);
        sb[SB_CHECKSUM..SB_CHECKSUM + 4].copy_from_slice(&sum.to_le_bytes());
    }
    Ok(())
}

/// The descriptors `table` of the file system whose superblock is `sb`, with the checksums
/// they carry once its UUID is `uuid` (`uninit_bg` checksums the UUID into each), and `sb`
/// given that UUID ([`set_superblock_uuid`]). The descriptors must carry the checksums this
/// reckons for the old UUID first, the proof that this reads them as the kernel does.
pub fn with_new_uuid(sb: &mut [u8], table: &[u8], uuid: [u8; 16]) -> Result<Vec<u8>, String> {
    let old = Layout::parse(sb)?;
    if table.len() < old.table_bytes() {
        return Err("the group descriptor table is short".into());
    }
    old.checksums_hold(table)?;
    set_superblock_uuid(sb, uuid)?;
    let new = Layout::parse(sb)?;
    let mut out = table[..new.table_bytes()].to_vec();
    if new.checksum != Checksum::None {
        for g in 0..new.groups {
            let at = g as usize * new.desc_bytes;
            let sum = new.desc_checksum(&out[at..at + new.desc_bytes], g);
            out[at + DESC_CHECKSUM..at + DESC_CHECKSUM + 2].copy_from_slice(&sum.to_le_bytes());
        }
    }
    Ok(out)
}

/// The bytes among the blocks ext4 counts as in use that it never wrote, by the descriptors in
/// `table`: past each group's used inodes, the inode table of a group not marked zeroed, and
/// the inode and block bitmaps of a group whose bitmap is still uninitialized (mke2fs and an
/// online resize write neither for such a group).
pub fn unwritten_bytes(layout: &Layout, table: &[u8]) -> u64 {
    if layout.checksum == Checksum::None {
        // Every group is initialized and every table written.
        return 0;
    }
    let mut blocks = 0u64;
    for g in 0..layout.groups {
        let group = layout.group(table, g);
        if group.flags & BG_INODE_ZEROED == 0 {
            blocks += layout.itable_blocks() - layout.used_itable_blocks(&group);
        }
        if group.flags & BG_INODE_UNINIT != 0 {
            blocks += 1;
        }
        if group.flags & BG_BLOCK_UNINIT != 0 {
            blocks += 1;
        }
    }
    blocks * layout.block_bytes
}

/// What [`plan_release`] would do: the byte ranges of zeroed inode tables to discard, and the
/// descriptor table with those groups' `INODE_ZEROED` mark taken off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// `(offset, length)` in bytes on the device, adjacent ranges joined.
    pub ranges: Vec<(u64, u64)>,
    pub table: Vec<u8>,
    /// The groups released.
    pub groups: u32,
    /// The bytes the ranges hold in all.
    pub bytes: u64,
}

/// Plans giving back the zeroed, unused part of every inode table in `table`. `None` when no
/// group has one. A file system this cannot safely change is an error, and nothing is planned:
/// one not unmounted cleanly, and one whose descriptors' checksums are not what this reckons.
pub fn plan_release(layout: &Layout, table: &[u8]) -> Result<Option<Release>, String> {
    if layout.checksum == Checksum::None {
        // Without group checksums every table is initialized, and used past any count.
        return Ok(None);
    }
    if !layout.clean {
        return Err(
            "the file system was not unmounted cleanly; it is left for the mount to recover".into(),
        );
    }
    if table.len() < layout.table_bytes() {
        return Err("the group descriptor table is short".into());
    }
    layout.checksums_hold(table)?;
    let mut out = table[..layout.table_bytes()].to_vec();
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    let (mut groups, mut bytes) = (0u32, 0u64);
    for g in 0..layout.groups {
        let group = layout.group(&out, g);
        if group.flags & BG_INODE_ZEROED == 0 {
            continue;
        }
        let used = layout.used_itable_blocks(&group);
        let free = layout.itable_blocks() - used;
        if free > 0 {
            let start = (group.inode_table + used) * layout.block_bytes;
            let len = free * layout.block_bytes;
            match ranges.last_mut() {
                Some((at, l)) if *at + *l == start => *l += len,
                _ => ranges.push((start, len)),
            }
            bytes += len;
        }
        // Even a group with no unused table loses the mark, so every group is in one state:
        // the kernel never zeroes, and the table past the used inodes is never written.
        let at = g as usize * layout.desc_bytes;
        let flags = group.flags & !BG_INODE_ZEROED;
        out[at + 0x12..at + 0x14].copy_from_slice(&flags.to_le_bytes());
        let sum = layout.desc_checksum(&out[at..at + layout.desc_bytes], g);
        out[at + DESC_CHECKSUM..at + DESC_CHECKSUM + 2].copy_from_slice(&sum.to_le_bytes());
        groups += 1;
    }
    if groups == 0 {
        return Ok(None);
    }
    Ok(Some(Release {
        ranges,
        table: out,
        groups,
        bytes,
    }))
}

/// The block device the file system is on, as [`release_zeroed_tables`] and
/// [`device_unwritten_bytes`] use it.
pub trait BlockDevice {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()>;
    /// Discards `len` bytes at `offset` (BLKDISCARD).
    fn discard(&mut self, offset: u64, len: u64) -> io::Result<()>;
    /// Puts what was written on the disk.
    fn flush(&mut self) -> io::Result<()>;
    /// The device's size in bytes (BLKGETSIZE64).
    fn size(&mut self) -> io::Result<u64> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

impl<T: BlockDevice + ?Sized> BlockDevice for &mut T {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        (**self).read_at(offset, buf)
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
        (**self).write_at(offset, buf)
    }
    fn discard(&mut self, offset: u64, len: u64) -> io::Result<()> {
        (**self).discard(offset, len)
    }
    fn flush(&mut self) -> io::Result<()> {
        (**self).flush()
    }
    fn size(&mut self) -> io::Result<u64> {
        (**self).size()
    }
}

/// Reads the layout and every group's descriptor from `device`: the descriptors of all groups
/// one after another, wherever their blocks are ([`Layout::desc_block_offset`]).
pub fn read_layout(device: &mut dyn BlockDevice) -> Result<(Layout, Vec<u8>), String> {
    let mut read = |at: u64, buf: &mut [u8]| device.read_at(at, buf);
    let layout = Layout::parse(&dsa_ext4::read_superblock(&mut read)?)?;
    let table = dsa_ext4::read_descriptors(&layout, &mut read)?;
    Ok((layout, table))
}

/// The bytes the file system on `device` counts as in use but never wrote
/// ([`unwritten_bytes`]). `device` may be mounted: its descriptors are read through the
/// device's page cache, which holds the mounted file system's own copy of them.
pub fn device_unwritten_bytes(device: &mut dyn BlockDevice) -> Result<u64, String> {
    let (layout, table) = read_layout(device)?;
    Ok(unwritten_bytes(&layout, &table))
}

/// What [`release_zeroed_tables`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Released {
    /// No group had a zeroed table to give back.
    Nothing,
    /// The groups' zeroed tables were discarded and their mark taken off.
    Released { groups: u32, bytes: u64 },
}

/// Gives back the zeroed, unused part of every inode table of the unmounted file system on
/// `device`: discards those blocks, then takes the groups' `INODE_ZEROED` mark off and writes
/// the descriptor blocks that changed. A discard that fails leaves the descriptors as they
/// were; the blocks it reached read as zeros, as before, and nothing reads them.
pub fn release_zeroed_tables(device: &mut dyn BlockDevice) -> Result<Released, String> {
    let (layout, table) = read_layout(device)?;
    let Some(release) = plan_release(&layout, &table)? else {
        return Ok(Released::Nothing);
    };
    for &(offset, len) in &release.ranges {
        device.discard(offset, len).map_err(|e| {
            format!(
                "{} MiB at {} MiB could not be discarded, so no group was changed: {e}",
                len >> 20,
                offset >> 20
            )
        })?;
    }
    let block = layout.block_bytes as usize;
    for (n, (old, new)) in table
        .chunks(block)
        .zip(release.table.chunks(block))
        .enumerate()
    {
        if old != new {
            // The primary copy, which the kernel and e2fsck read; a backup is read only when
            // the primary is damaged, and its INODE_ZEROED mark then only zeroes a table again.
            device
                .write_at(layout.desc_block_offset(n as u64), new)
                .map_err(|e| format!("a group descriptor block could not be written: {e}"))?;
        }
    }
    device
        .flush()
        .map_err(|e| format!("the group descriptors could not be put on the disk: {e}"))?;
    Ok(Released::Released {
        groups: release.groups,
        bytes: release.bytes,
    })
}

/// The command line mode init runs before `/data` is mounted.
pub const MODE: &str = "--data-itable";

/// Gives back the zeroed inode tables of `device` ([`release_zeroed_tables`]) and says what
/// happened in one line to `say`, which goes to Android's kernel log. Returns the exit status:
/// 0 whatever happened, since `/data` mounts as it is either way.
pub fn run(device: io::Result<&mut dyn BlockDevice>, say: &dyn Fn(&str)) -> i32 {
    let device = match device {
        Ok(device) => device,
        Err(e) => {
            say(&format!(
                "disk: /data's partition could not be opened to give back its zeroed inode \
                 tables, so they stay as they are: {e}"
            ));
            return 0;
        }
    };
    match release_zeroed_tables(device) {
        Ok(Released::Nothing) => {}
        Ok(Released::Released { groups, bytes }) => say(&format!(
            "disk: discarded {} MiB of zeroed inode tables in {groups} groups of /data, which \
             the host's disk file may drop",
            bytes >> 20
        )),
        Err(why) => say(&format!(
            "disk: /data's zeroed inode tables stay as they are, and /data is unchanged: {why}"
        )),
    }
    0
}

/// `/data`'s block device on Android.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod system {
    use std::fs::File;
    use std::io;
    use std::os::unix::fs::FileExt;
    use std::os::unix::io::AsRawFd;

    use super::BlockDevice;

    /// `/data`'s partition.
    pub const USERDATA: &str = "/dev/block/by-name/userdata";

    /// `BLKDISCARD`, `_IO(0x12, 119)`: discards a byte range of a block device.
    pub const BLKDISCARD: u32 = 0x1277;

    /// `BLKGETSIZE64`, `_IOR(0x12, 114, size_t)`: a block device's size in bytes.
    pub const BLKGETSIZE64: u32 = 0x8008_1272;

    /// The environment variable init names the descriptor it opened for a service's
    /// `file /dev/block/by-name/userdata r` in: `ANDROID_FILE_` and the path with every
    /// character that is not a letter or a digit made `_`.
    pub fn control_file_variable(path: &str) -> String {
        let name: String = path
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        format!("ANDROID_FILE_{name}")
    }

    /// A block device open as a file.
    pub struct Device(pub File);

    impl Device {
        /// The descriptor init opened for this service on `path` (read only), which lets a
        /// daemon that may not open the device itself read it.
        pub fn from_init(path: &str) -> io::Result<Device> {
            use std::os::unix::io::FromRawFd;
            let variable = control_file_variable(path);
            let fd: i32 = std::env::var(&variable)
                .map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("init gave no descriptor for {path} ({variable})"),
                    )
                })?
                .trim()
                .parse()
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
            // SAFETY: init opened this descriptor for this process alone and nothing else
            // here owns it; the variable is read once.
            Ok(Device(unsafe { File::from_raw_fd(fd) }))
        }

        /// `path` opened to change it, only while no file system is mounted from it
        /// (O_EXCL on a block device fails with EBUSY while one is).
        pub fn open_unmounted(path: &str) -> io::Result<Device> {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_EXCL | libc::O_CLOEXEC)
                .open(path)
                .map(Device)
        }
    }

    impl BlockDevice for Device {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            self.0.read_exact_at(buf, offset)
        }

        fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
            self.0.write_all_at(buf, offset)
        }

        fn discard(&mut self, offset: u64, len: u64) -> io::Result<()> {
            let range: [u64; 2] = [offset, len];
            // SAFETY: an open block device and a pointer to two u64, start and length.
            let done = unsafe { libc::ioctl(self.0.as_raw_fd(), BLKDISCARD as _, range.as_ptr()) };
            if done != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.0.sync_all()
        }

        fn size(&mut self) -> io::Result<u64> {
            let mut bytes: u64 = 0;
            // SAFETY: an open block device and a pointer to the u64 the kernel fills.
            let done = unsafe {
                libc::ioctl(
                    self.0.as_raw_fd(),
                    BLKGETSIZE64 as _,
                    &mut bytes as *mut u64,
                )
            };
            if done != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(bytes)
        }
    }
}
