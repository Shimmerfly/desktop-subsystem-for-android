//! zram's backing device, and the runs that write zram's coldest pages to it.
//!
//! The host attaches a disk of the guest's own for it, with one partition named
//! [`PARTITION_NAME`], and says so in the boot's bootconfig (`androidboot.dsa.zram_backing`).
//! Before the swap starts, init runs `dsa-channeld --zram-backing` as root ([`setup`]), which:
//!
//! - finds the partition by its name in sysfs ([`partition_of`]);
//! - lays a dm-crypt mapping over it ([`crypt_params`]) with a key of [`KEY_BYTES`] random
//!   bytes that exists only in the kernel's memory for this boot. Swapped pages are the apps'
//!   memory, decrypted: what a boot wrote is unreadable once it ends, as it was on its earlier
//!   backing file in `/data` (with its key for one boot), whatever is left in the host's file.
//!   The cost is a few microseconds of AES for each 4 KiB page and the mapping's own pools (about
//!   1 MiB);
//! - names the mapping zram's backing device. zram writes and reads it with block requests of
//!   its own, which never pass through the page cache (as direct I/O does), so nothing it writes
//!   back stays in the guest's memory.
//!
//! The daemon decides when a run is due ([`crate::writeback`]) and init then runs
//! `dsa-channeld --zram-writeback` as root ([`run`]), which marks the pages unused for the
//! run's age idle, marks the pages of the process that receives push notifications used again
//! ([`is_kept`]), writes the incompressible idle pages first and then the rest within the run's
//! budget, and logs what it did. A page on the disk is read back on its next touch: about 100
//! µs through the virtual disk and the decryption, where zram decompresses one in about 5. A
//! push notification that woke Google Play services after an hour would read hundreds of its
//! pages back one at a time, a delay of tenths of a second, so Google Play services keep
//! theirs in zram.
//!
//! The decisions and the formats are here, testable anywhere; the system calls are in the
//! `system` part, on Linux and Android only.

use std::time::Duration;

/// The partition the host's disk for zram has (`dsa_host_core::disk::zram_backing`).
pub const PARTITION_NAME: &str = "dsa_zram_backing";
/// The dm-crypt mapping's name.
pub const MAPPING_NAME: &str = "dsa-zram-backing";
/// The cipher: AES in XTS mode, as Android encrypts file contents, with the sector number as
/// its tweak.
pub const CIPHER: &str = "aes-xts-plain64";
/// The key's length: two AES-256 keys, as XTS takes.
pub const KEY_BYTES: usize = 64;
/// dm-crypt's sector: zram writes whole 4 KiB pages, so one tweak a page rather than eight.
pub const CRYPT_SECTOR_BYTES: u64 = 4096;
/// The processes whose swapped pages stay in zram: Google Play services, which hold the push
/// connection and receive each message (on the owner's PC, 1.0.1-dev.42, `GCM: Message from`
/// came from `com.google.android.gms` itself). A process whose name is one of these, or one of
/// these followed by `.` or `:` (`com.google.android.gms.persistent`), is kept. DSA's agent,
/// which hands each notification to the host, runs every half minute, so what it uses stays
/// warm and is never old enough to be written; its 5 MiB in zram are its cold rest.
pub const KEPT: [&str; 1] = ["com.google.android.gms"];
/// How long [`setup`] waits for ueventd to make the mapping's device node.
pub const NODE_WAIT: Duration = Duration::from_secs(5);
/// The most pages one read of zram's device touches.
pub const TOUCH_PAGES: u64 = 64;

/// The partition [`setup`] found: its block device's name, numbers and size in 512-byte
/// sectors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partition {
    pub block: String,
    pub major: u32,
    pub minor: u32,
    pub sectors: u64,
}

/// The partition `block` is, from its sysfs `uevent` and `size`, when it is the one the host
/// made for zram ([`PARTITION_NAME`]).
pub fn partition_of(block: &str, uevent: &str, size: &str) -> Option<Partition> {
    let (mut major, mut minor, mut name, mut partition) = (None, None, None, false);
    for line in uevent.lines() {
        match line.split_once('=') {
            Some(("MAJOR", v)) => major = v.trim().parse().ok(),
            Some(("MINOR", v)) => minor = v.trim().parse().ok(),
            Some(("PARTNAME", v)) => name = Some(v.trim()),
            Some(("DEVTYPE", v)) => partition = v.trim() == "partition",
            _ => {}
        }
    }
    if !partition || name != Some(PARTITION_NAME) {
        return None;
    }
    Some(Partition {
        block: block.to_string(),
        major: major?,
        minor: minor?,
        sectors: size.trim().parse().ok()?,
    })
}

/// Why the setup found no partition named [`PARTITION_NAME`]: none is there, or the block
/// devices whose files `unread` could not be read (each "reading <path>: <error>") may be it.
pub fn no_partition(unread: &[String]) -> String {
    if unread.is_empty() {
        format!(
            "no block device in /sys/class/block is a partition named {PARTITION_NAME}: the host \
             attached no disk for it"
        )
    } else {
        format!(
            "no block device in /sys/class/block is a partition named {PARTITION_NAME}, and these \
             could not be read: {}",
            unread.join("; ")
        )
    }
}

/// Linux's "no such process" error number.
pub const ESRCH: i32 = 3;

/// Whether `error`, from a process's file in `/proc`, says the process has ended since it was
/// listed, rather than that the file was refused.
pub fn gone(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound || error.raw_os_error() == Some(ESRCH)
}

/// The text of the kernel's error number `errno`, with the number.
fn os_error(errno: i32) -> String {
    std::io::Error::from_raw_os_error(errno).to_string()
}

/// The mapping's length for a partition of `sectors` (512 bytes each): whole crypt sectors.
pub fn crypt_sectors(sectors: u64) -> u64 {
    sectors - sectors % (CRYPT_SECTOR_BYTES / 512)
}

/// dm-crypt's table parameters over the device `major:minor` with `key`: the cipher, the key in
/// hex, no IV offset, the device, its start, and the options: decrypt and encrypt in the
/// caller's context rather than a work queue (a page read back waits for nothing else), and
/// 4 KiB sectors.
pub fn crypt_params(key: &[u8], major: u32, minor: u32) -> String {
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{CIPHER} {hex} 0 {major}:{minor} 0 3 no_read_workqueue no_write_workqueue sector_size:{CRYPT_SECTOR_BYTES}"
    )
}

/// The device-mapper control interface (`linux/dm-ioctl.h`): each call passes a `struct
/// dm_ioctl` and what follows it in one buffer, which the kernel writes its answer back into.
pub mod dm {
    /// `sizeof(struct dm_ioctl)`.
    pub const HEADER_BYTES: usize = 312;
    /// `sizeof(struct dm_target_spec)`.
    pub const SPEC_BYTES: usize = 40;
    const NAME_BYTES: usize = 128;
    const TARGET_TYPE_BYTES: usize = 16;
    /// The interface version asked for: any 4.x kernel.
    pub const VERSION: [u32; 3] = [4, 0, 0];
    /// Wipe the kernel's copy of the buffer once the call is done: the table holds the key.
    pub const SECURE_DATA_FLAG: u32 = 1 << 15;

    const fn iowr(nr: u32) -> u32 {
        (3 << 30) | ((HEADER_BYTES as u32) << 16) | (0xfd << 8) | nr
    }
    pub const DEV_CREATE: u32 = iowr(3);
    pub const DEV_REMOVE: u32 = iowr(4);
    /// With no suspend flag: activate the table loaded last.
    pub const DEV_SUSPEND: u32 = iowr(6);
    pub const TABLE_LOAD: u32 = iowr(9);

    /// A call's buffer of `size` bytes for the mapping `name`, with the header filled in.
    pub fn header(name: &str, size: usize, target_count: u32, flags: u32) -> Vec<u8> {
        let size = size.max(HEADER_BYTES);
        let mut b = vec![0u8; size];
        for (i, v) in VERSION.iter().enumerate() {
            b[i * 4..i * 4 + 4].copy_from_slice(&v.to_ne_bytes());
        }
        b[12..16].copy_from_slice(&(size as u32).to_ne_bytes());
        b[16..20].copy_from_slice(&(HEADER_BYTES as u32).to_ne_bytes());
        b[20..24].copy_from_slice(&target_count.to_ne_bytes());
        b[28..32].copy_from_slice(&flags.to_ne_bytes());
        let name = name.as_bytes();
        let n = name.len().min(NAME_BYTES - 1);
        b[48..48 + n].copy_from_slice(&name[..n]);
        b
    }

    /// The buffer that loads one `target` of `sectors` with `params` into `name`'s table. The
    /// parameters are followed by a NUL and padding to 8 bytes, as the kernel checks.
    pub fn table_load(name: &str, sectors: u64, target: &str, params: &[u8]) -> Vec<u8> {
        let params_len = (params.len() + 1).div_ceil(8) * 8;
        let size = HEADER_BYTES + SPEC_BYTES + params_len;
        let mut b = header(name, size, 1, SECURE_DATA_FLAG);
        let s = HEADER_BYTES;
        b[s + 8..s + 16].copy_from_slice(&sectors.to_ne_bytes());
        b[s + 20..s + 24].copy_from_slice(&((SPEC_BYTES + params_len) as u32).to_ne_bytes());
        let t = target.as_bytes();
        let n = t.len().min(TARGET_TYPE_BYTES - 1);
        b[s + 24..s + 24 + n].copy_from_slice(&t[..n]);
        b[s + SPEC_BYTES..s + SPEC_BYTES + params.len()].copy_from_slice(params);
        b
    }

    /// The device numbers the kernel answered in `reply`'s `dev` (`huge_encode_dev`).
    pub fn dev_of(reply: &[u8]) -> Option<(u32, u32)> {
        let dev = u64::from_ne_bytes(reply.get(40..48)?.try_into().ok()?);
        let major = ((dev >> 8) & 0xfff) as u32;
        let minor = ((dev & 0xff) | ((dev >> 12) & 0xf_ff00)) as u32;
        Some((major, minor))
    }
}

/// Which of [`KEPT`] the process whose `/proc/<pid>/cmdline` is `cmdline` is, if any.
pub fn is_kept(cmdline: &[u8]) -> Option<&'static str> {
    let end = cmdline
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(cmdline.len());
    let name = std::str::from_utf8(&cmdline[..end]).ok()?;
    KEPT.into_iter().find(|kept| {
        name.strip_prefix(kept)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', ':']))
    })
}

/// The address ranges of `/proc/<pid>/maps` that may hold swapped pages: private mappings that
/// are anonymous, named by the kernel (`[heap]`, `[anon:...]`, `[stack]`), or writable (a file's
/// pages a process wrote are its own). Shared and read-only file mappings are read back from
/// their file and never swapped.
pub fn swappable_ranges(maps: &str) -> Vec<(u64, u64)> {
    maps.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let range = fields.next()?;
            let perms = fields.next()?.as_bytes();
            let path = fields.nth(3).unwrap_or("");
            if perms.len() < 4 || perms[3] != b'p' {
                return None;
            }
            if perms[1] != b'w' && !path.is_empty() && !path.starts_with('[') {
                return None;
            }
            let (start, end) = range.split_once('-')?;
            Some((
                u64::from_str_radix(start, 16).ok()?,
                u64::from_str_radix(end, 16).ok()?,
            ))
        })
        .collect()
}

/// A `/proc/<pid>/pagemap` entry's swap type and offset, for a page that is swapped out (bit
/// 62, and not present, bit 63). The kernel shows them only to a reader with `CAP_SYS_ADMIN`.
pub fn swap_entry(entry: u64) -> Option<(u32, u64)> {
    if entry & (1 << 62) == 0 || entry & (1 << 63) != 0 {
        return None;
    }
    Some(((entry & 0x1f) as u32, (entry >> 5) & ((1 << 50) - 1)))
}

/// The swap type of `device` in `/proc/swaps`: its place among the areas, which the kernel lists
/// in the order of their types. zram0 is the first swap a boot turns on, so its type is 0.
pub fn swap_type(proc_swaps: &str, device: &str) -> Option<u32> {
    proc_swaps
        .lines()
        .skip(1)
        .position(|line| line.split_whitespace().next() == Some(device))
        .map(|at| at as u32)
}

/// `slots` sorted and gathered into runs of consecutive slots, `(first, count)`, each at most
/// `max_len` long.
pub fn runs(mut slots: Vec<u64>, max_len: u64) -> Vec<(u64, u64)> {
    slots.sort_unstable();
    slots.dedup();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for slot in slots {
        match out.last_mut() {
            Some((first, count)) if *first + *count == slot && *count < max_len => *count += 1,
            _ => out.push((slot, 1)),
        }
    }
    out
}

/// What `/proc/diskstats` says of one device's reads since boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskReads {
    pub reads: u64,
    pub ms: u64,
}

impl DiskReads {
    /// The average time of one read, in microseconds.
    pub fn average_us(&self) -> Option<u64> {
        (self.reads > 0).then(|| self.ms * 1000 / self.reads)
    }
}

/// `name`'s reads in `/proc/diskstats`: `major minor name reads merged sectors ms ...`.
pub fn disk_reads(diskstats: &str, name: &str) -> Option<DiskReads> {
    diskstats.lines().find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.get(2) != Some(&name) {
            return None;
        }
        Some(DiskReads {
            reads: fields.get(3)?.parse().ok()?,
            ms: fields.get(6)?.parse().ok()?,
        })
    })
}

/// Linux's error numbers zram answers a writeback with.
pub const EIO: i32 = 5;
pub const EAGAIN: i32 = 11;
pub const ENOSPC: i32 = 28;

/// How one write to zram's `writeback` went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Every page of its kind was written.
    Done,
    /// The run's budget ran out (`EIO` with `writeback_limit` at 0).
    BudgetSpent,
    /// The backing device is full (`ENOSPC`).
    DiskFull,
    /// Another pass over zram's pages (the idle reclaim's recompression) was running (`EAGAIN`).
    Busy,
    /// Something else, with its error number: a page the disk refused, among others.
    Failed(i32),
    /// zram refused the run's budget (`writeback_limit`), with its error number, so nothing was
    /// written.
    BudgetRefused(i32),
    /// Not asked for: the run could not keep Google Play services' pages in zram.
    NotTried,
}

impl Step {
    /// The step from the write's result, `Err` holding its error number, and what was left of the
    /// budget afterwards.
    pub fn of(result: Result<(), i32>, limit_left: u64) -> Step {
        match result {
            Ok(()) => Step::Done,
            Err(EIO) if limit_left == 0 => Step::BudgetSpent,
            Err(ENOSPC) => Step::DiskFull,
            Err(EAGAIN) => Step::Busy,
            Err(e) => Step::Failed(e),
        }
    }

    fn describe(self) -> String {
        match self {
            Step::Done => "all written".into(),
            Step::BudgetSpent => "the budget ran out".into(),
            Step::DiskFull => "the backing device is full".into(),
            Step::Busy => "zram was busy with another pass".into(),
            Step::Failed(e) => format!(
                "writing {}/writeback failed: {}",
                crate::writeback::ZRAM,
                os_error(e)
            ),
            Step::BudgetRefused(e) => format!(
                "{}/writeback_limit refused the budget: {}",
                crate::writeback::ZRAM,
                os_error(e)
            ),
            Step::NotTried => "not tried".into(),
        }
    }
}

/// One process whose swapped pages the run kept in zram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptProcess {
    pub name: String,
    pub pid: u32,
    pub pages: u64,
}

/// What one run did, as the helper logs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunReport {
    pub age_secs: u64,
    pub budget_pages: u64,
    pub kept: Vec<KeptProcess>,
    /// Why nothing was kept, when nothing could be.
    pub kept_failure: Option<String>,
    pub huge: Step,
    pub idle: Option<Step>,
    pub written_pages: u64,
    pub store_before_kb: u64,
    pub store_after_kb: u64,
    pub reads: Option<DiskReads>,
    pub took: Duration,
    /// What the run could not do after its writes (taking the budget back, compacting zram,
    /// reporting free pages again), each as "<operation> <path>: <error>".
    pub undone: Vec<String>,
}

impl RunReport {
    /// The log line.
    pub fn line(&self) -> String {
        let kept_pages: u64 = self.kept.iter().map(|k| k.pages).sum();
        let kept = match &self.kept_failure {
            Some(why) => format!("kept nothing in zram ({why})"),
            None => {
                let each: Vec<String> = self
                    .kept
                    .iter()
                    .map(|k| format!("{} {} KiB", k.name, k.pages * 4))
                    .collect();
                format!(
                    "kept {} KiB of Google Play services' swapped pages in zram ({})",
                    kept_pages * 4,
                    if each.is_empty() {
                        "none swapped".to_string()
                    } else {
                        each.join(", ")
                    }
                )
            }
        };
        let idle = self.idle.unwrap_or(Step::NotTried).describe();
        let reads = match self
            .reads
            .and_then(|r| r.average_us().map(|us| (r.reads, us)))
        {
            Some((n, us)) => format!(
                "the backing device has served {n} reads since boot, {us} µs each on average"
            ),
            None => "the backing device has served no read since boot".into(),
        };
        let undone = if self.undone.is_empty() {
            String::new()
        } else {
            format!("; not done: {}", self.undone.join("; "))
        };
        format!(
            "zram writeback run: marked pages unused for {} s idle, {kept}, wrote {} KiB of a \
             budget of {} KiB in {} ms (incompressible pages: {}; the rest: {idle}); zram store \
             {} -> {} KiB; {reads}{undone}",
            self.age_secs,
            self.written_pages * 4,
            self.budget_pages * 4,
            self.took.as_millis(),
            self.huge.describe(),
            self.store_before_kb,
            self.store_after_kb,
        )
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod system {
    use super::*;
    use crate::writeback::{has_backing_device, BackingStat, ZramStat, ZRAM};
    use std::fs;
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    use std::os::unix::io::AsRawFd;
    use std::time::Instant;

    const CONTROL: &str = "/dev/device-mapper";
    const ZRAM_DEVICE: &str = "/dev/block/zram0";
    const BLOCKS: &str = "/sys/class/block";
    const PROC: &str = "/proc";
    const REREPORT: &str = "/sys/module/page_reporting/parameters/rereport";

    fn read(path: &str) -> Result<String, String> {
        fs::read_to_string(path).map_err(|e| format!("reading {path}: {e}"))
    }

    /// One device-mapper call on the control device: Err holds the error's text.
    fn ioctl(file: &fs::File, request: u32, buf: &mut [u8]) -> Result<(), String> {
        // SAFETY: the buffer is as large as the size its header gives, which is all the kernel
        // reads or writes, and it outlives the call.
        let r = unsafe { libc::ioctl(file.as_raw_fd(), request as _, buf.as_mut_ptr()) };
        if r < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(())
    }

    fn random_key() -> Result<[u8; KEY_BYTES], String> {
        let mut key = [0u8; KEY_BYTES];
        let mut filled = 0;
        while filled < key.len() {
            // SAFETY: writes at most the rest of the buffer.
            let n = unsafe {
                libc::getrandom(key[filled..].as_mut_ptr().cast(), key.len() - filled, 0)
            };
            if n < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(format!("getrandom() for the mapping's key: {error}"));
            }
            filled += n as usize;
        }
        Ok(key)
    }

    /// The partition named [`PARTITION_NAME`] among the block devices: each entry of
    /// `/sys/class/block` is a link to the device's folder, whose uevent and size are read.
    fn find_partition() -> Result<Partition, String> {
        let entries = fs::read_dir(BLOCKS).map_err(|e| format!("listing {BLOCKS}: {e}"))?;
        let mut unread = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    unread.push(format!("listing {BLOCKS}: {e}"));
                    continue;
                }
            };
            let block = entry.file_name().to_string_lossy().into_owned();
            // Loop, zram, device-mapper and RAM disks are the guest's own, never the host's.
            if ["loop", "zram", "dm-", "ram"]
                .iter()
                .any(|own| block.starts_with(own))
            {
                continue;
            }
            let files = (
                read(&format!("{BLOCKS}/{block}/uevent")),
                read(&format!("{BLOCKS}/{block}/size")),
            );
            let (uevent, size) = match files {
                (Ok(uevent), Ok(size)) => (uevent, size),
                (Err(e), _) | (_, Err(e)) => {
                    unread.push(e);
                    continue;
                }
            };
            if let Some(found) = partition_of(&block, &uevent, &size) {
                return Ok(found);
            }
        }
        Err(no_partition(&unread))
    }

    /// Makes the dm-crypt mapping over `part` and returns its device numbers.
    fn map(part: &Partition) -> Result<(u32, u32), String> {
        let sectors = crypt_sectors(part.sectors);
        if sectors == 0 {
            return Err(format!(
                "{} has {} sectors, too few for a mapping",
                part.block, part.sectors
            ));
        }
        let control = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(CONTROL)
            .map_err(|e| format!("opening {CONTROL} for reading and writing: {e}"))?;
        // The key lives in this process only until the table holds it, and in the kernel's
        // memory until the VM ends.
        let mut key = random_key()?;
        let mut table = {
            let mut params = crypt_params(&key, part.major, part.minor).into_bytes();
            key.fill(0);
            let table = dm::table_load(MAPPING_NAME, sectors, "crypt", &params);
            params.fill(0);
            table
        };
        let mut create = dm::header(MAPPING_NAME, dm::HEADER_BYTES, 0, 0);
        if let Err(e) = ioctl(&control, dm::DEV_CREATE, &mut create) {
            table.fill(0);
            return Err(format!(
                "making the mapping {MAPPING_NAME} with DM_DEV_CREATE on {CONTROL}: {e}"
            ));
        }
        let loaded = ioctl(&control, dm::TABLE_LOAD, &mut table).map_err(|e| {
            format!(
                "loading the mapping's table ({CIPHER} over {}:{}, {}) with DM_TABLE_LOAD on \
                 {CONTROL}: {e}",
                part.major, part.minor, part.block
            )
        });
        table.fill(0);
        let loaded = loaded.and_then(|()| {
            let mut resume = dm::header(MAPPING_NAME, dm::HEADER_BYTES, 0, 0);
            ioctl(&control, dm::DEV_SUSPEND, &mut resume).map_err(|e| {
                format!("activating the mapping with DM_DEV_SUSPEND on {CONTROL}: {e}")
            })
        });
        let dev = loaded.and_then(|()| {
            dm::dev_of(&create).ok_or_else(|| {
                format!("DM_DEV_CREATE on {CONTROL} answered no device for the mapping")
            })
        });
        match dev {
            Err(why) => Err(with_removal(why, remove(&control))),
            Ok(dev) => Ok(dev),
        }
    }

    /// Removes the mapping after a failure: Err holds what refused it.
    fn remove(control: &fs::File) -> Result<(), String> {
        let mut remove = dm::header(MAPPING_NAME, dm::HEADER_BYTES, 0, 0);
        ioctl(control, dm::DEV_REMOVE, &mut remove).map_err(|e| {
            format!("removing the mapping {MAPPING_NAME} with DM_DEV_REMOVE on {CONTROL}: {e}")
        })
    }

    fn remove_mapping() -> Result<(), String> {
        let control = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(CONTROL)
            .map_err(|e| format!("opening {CONTROL} to remove the mapping: {e}"))?;
        remove(&control)
    }

    /// `why`, and what also failed when the mapping was removed after it.
    fn with_removal(why: String, removed: Result<(), String>) -> String {
        match removed {
            Ok(()) => why,
            Err(also) => format!("{why}; then {also}"),
        }
    }

    fn set_up() -> Result<String, String> {
        let current = read(&format!("{ZRAM}/backing_dev"))?;
        if has_backing_device(&current) {
            return Ok(format!(
                "zram already has its backing device {}",
                current.trim()
            ));
        }
        let size: u64 = read(&format!("{ZRAM}/disksize"))?
            .trim()
            .parse()
            .unwrap_or(0);
        if size > 0 {
            return Err(format!(
                "{ZRAM}/disksize is already {size}, and zram takes a backing device only before \
                 it is sized"
            ));
        }
        let part = find_partition()?;
        let (major, minor) = map(&part)?;
        // ueventd makes the node with the label of its link /dev/block/mapper/<name>.
        let node = format!("/dev/block/dm-{minor}");
        let waited = Instant::now();
        loop {
            match fs::metadata(&node) {
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(with_removal(
                        format!(
                            "looking at {node}, the mapping's node, which ueventd labels as \
                             /dev/block/mapper/{MAPPING_NAME}: {e}"
                        ),
                        remove_mapping(),
                    ));
                }
            }
            if waited.elapsed() >= NODE_WAIT {
                return Err(with_removal(
                    format!("ueventd made no {node} within {} s", NODE_WAIT.as_secs()),
                    remove_mapping(),
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // The kernel opens the node for reading and writing as this process.
        if let Err(e) = fs::write(format!("{ZRAM}/backing_dev"), &node) {
            return Err(with_removal(
                format!(
                    "writing {node} to {ZRAM}/backing_dev, which opens it for reading and \
                     writing: {e}"
                ),
                remove_mapping(),
            ));
        }
        Ok(format!(
            "zram's backing device is {node} ({major}:{minor}), a dm-crypt mapping ({CIPHER}, \
             {CRYPT_SECTOR_BYTES}-byte sectors) with a key made for this boot alone, over {} \
             ({PARTITION_NAME}, {} MiB), the disk the host attached for it; zram writes and reads \
             it with block requests of its own, which bypass the page cache as direct I/O does, \
             so nothing it writes back stays in the guest's memory",
            part.block,
            part.sectors / 2048
        ))
    }

    /// `dsa-channeld --zram-backing`: names the host's disk, encrypted, zram's backing device,
    /// writing what it did through `say`. Returns the exit status; zram works without it.
    pub fn setup(say: &dyn Fn(&str)) -> i32 {
        match set_up() {
            Ok(line) => {
                say(&line);
                0
            }
            Err(why) => {
                say(&format!(
                    "zram has no backing device this boot: {why}; what stays cold in zram stays \
                     in memory"
                ));
                1
            }
        }
    }

    /// The pagemap entries of `ranges` in `pagemap`, as swap slots of `swap_type`.
    fn slots_of(pagemap: &fs::File, ranges: &[(u64, u64)], page: u64, swap_type: u32) -> Vec<u64> {
        const CHUNK: u64 = 64 * 1024;
        let mut slots = Vec::new();
        let mut buf = vec![0u8; (CHUNK * 8) as usize];
        for &(start, end) in ranges {
            let mut at = start / page;
            let last = end / page;
            while at < last {
                let n = (last - at).min(CHUNK);
                let bytes = &mut buf[..(n * 8) as usize];
                if pagemap.read_exact_at(bytes, at * 8).is_err() {
                    break;
                }
                for entry in bytes.chunks_exact(8) {
                    let entry = u64::from_ne_bytes(entry.try_into().unwrap());
                    if let Some((kind, offset)) = swap_entry(entry) {
                        if kind == swap_type && offset > 0 {
                            slots.push(offset);
                        }
                    }
                }
                at += n;
            }
        }
        slots
    }

    /// Marks the swapped pages of the processes in [`KEPT`] used, so the run that follows leaves
    /// them in zram: a read of a zram slot clears its idle mark and renews its time. Reads with
    /// O_DIRECT, so nothing lands in zram0's own page cache.
    fn keep_notification_path() -> Result<Vec<KeptProcess>, String> {
        let swaps = read("/proc/swaps")?;
        let swap_type = swap_type(&swaps, ZRAM_DEVICE)
            .ok_or_else(|| format!("{ZRAM_DEVICE} is not swapped on"))?;
        // SAFETY: sysconf has no preconditions.
        let page = (unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096)) as u64;
        let mut kept = Vec::new();
        let mut all = Vec::new();
        let entries = fs::read_dir(PROC).map_err(|e| format!("listing {PROC}: {e}"))?;
        // A process that ended since the listing is skipped. Any other refusal ends the step:
        // a refused command line may be Google Play services', whose pages must not go to the
        // disk, so the run then writes nothing and says which file refused it.
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let cmdline = match fs::read(format!("{PROC}/{pid}/cmdline")) {
                Ok(cmdline) => cmdline,
                Err(e) if gone(&e) => continue,
                Err(e) => return Err(format!("reading {PROC}/{pid}/cmdline: {e}")),
            };
            if is_kept(&cmdline).is_none() {
                continue;
            }
            let name = String::from_utf8_lossy(
                &cmdline[..cmdline
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(cmdline.len())],
            )
            .into_owned();
            let maps = match fs::read_to_string(format!("{PROC}/{pid}/maps")) {
                Ok(maps) => maps,
                Err(e) if gone(&e) => continue,
                Err(e) => return Err(format!("reading {PROC}/{pid}/maps of {name}: {e}")),
            };
            let pagemap = match fs::File::open(format!("{PROC}/{pid}/pagemap")) {
                Ok(pagemap) => pagemap,
                Err(e) if gone(&e) => continue,
                Err(e) => return Err(format!("opening {PROC}/{pid}/pagemap of {name}: {e}")),
            };
            let slots = slots_of(&pagemap, &swappable_ranges(&maps), page, swap_type);
            kept.push(KeptProcess {
                name,
                pid,
                pages: slots.len() as u64,
            });
            all.extend(slots);
        }
        let device = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECT)
            .open(ZRAM_DEVICE)
            .map_err(|e| format!("opening {ZRAM_DEVICE} for reading with O_DIRECT: {e}"))?;
        // O_DIRECT reads into memory aligned to the page.
        let mut buf = vec![0u8; ((TOUCH_PAGES + 1) * page) as usize];
        let skip = buf.as_ptr().align_offset(page as usize);
        for (first, count) in runs(all, TOUCH_PAGES) {
            let bytes = &mut buf[skip..skip + (count * page) as usize];
            let _ = device.read_exact_at(bytes, first * page);
        }
        Ok(kept)
    }

    fn write(path: &str, value: &str) -> Result<(), i32> {
        fs::write(path, value).map_err(|e| e.raw_os_error().unwrap_or(EIO))
    }

    /// Writes `value` to `path`, noting in `undone` what refused it.
    fn write_noting(path: &str, value: &str, undone: &mut Vec<String>) {
        if let Err(e) = write(path, value) {
            undone.push(format!("writing {value} to {path}: {}", os_error(e)));
        }
    }

    /// zram's `mm_stat`; what could not be read is noted in `undone`.
    fn zram_stat(undone: &mut Vec<String>) -> ZramStat {
        let path = format!("{ZRAM}/mm_stat");
        match read(&path).map(|t| ZramStat::parse(&t)) {
            Ok(Some(stat)) => stat,
            Ok(None) => {
                undone.push(format!("reading {path}: not zram's statistics"));
                ZramStat::default()
            }
            Err(why) => {
                undone.push(why);
                ZramStat::default()
            }
        }
    }

    /// zram's `bd_stat`; what could not be read is noted in `undone`.
    fn backing_stat(undone: &mut Vec<String>) -> BackingStat {
        let path = format!("{ZRAM}/bd_stat");
        match read(&path).map(|t| BackingStat::parse(&t)) {
            Ok(Some(stat)) => stat,
            Ok(None) => {
                undone.push(format!(
                    "reading {path}: not the backing device's statistics"
                ));
                BackingStat::default()
            }
            Err(why) => {
                undone.push(why);
                BackingStat::default()
            }
        }
    }

    /// What is left of the run's budget. A limit that cannot be read is noted in `undone` and
    /// taken for some left, so an EIO from the writeback reads as a failure, not a spent budget.
    fn limit_left(undone: &mut Vec<String>) -> u64 {
        let path = format!("{ZRAM}/writeback_limit");
        match read(&path).map(|t| t.trim().parse()) {
            Ok(Ok(left)) => left,
            Ok(Err(_)) => {
                undone.push(format!("reading {path}: not a number"));
                1
            }
            Err(why) => {
                undone.push(why);
                1
            }
        }
    }

    /// `dsa-channeld --zram-writeback`: one run of at most `pages` 4 KiB pages unused for
    /// `age_secs`, writing what it did through `say`.
    pub fn run(pages: u64, age_secs: u64, say: &dyn Fn(&str)) -> i32 {
        let began = Instant::now();
        let mut undone = Vec::new();
        let before = zram_stat(&mut undone);
        let backing_before = backing_stat(&mut undone);
        let mut report = RunReport {
            age_secs,
            budget_pages: pages,
            kept: Vec::new(),
            kept_failure: None,
            huge: Step::Done,
            idle: None,
            written_pages: 0,
            store_before_kb: before.mem_used_kb,
            store_after_kb: before.mem_used_kb,
            reads: None,
            took: Duration::ZERO,
            undone: Vec::new(),
        };
        if let Err(e) = write(&format!("{ZRAM}/idle"), &age_secs.to_string()) {
            say(&format!(
                "zram writeback run: writing {age_secs} to {ZRAM}/idle to mark idle pages failed: \
                 {}; nothing written",
                os_error(e)
            ));
            return 1;
        }
        match keep_notification_path() {
            Ok(kept) => report.kept = kept,
            Err(why) => report.kept_failure = Some(why),
        }
        // Nothing is written without a budget: with the limit on and none given, zram writes
        // nothing. A run that cannot keep Google Play services' pages writes nothing either.
        if report.kept_failure.is_none() {
            if let Err(e) = write(&format!("{ZRAM}/writeback_limit"), &pages.to_string()) {
                report.huge = Step::BudgetRefused(e);
            } else {
                report.huge = Step::of(
                    write(&format!("{ZRAM}/writeback"), "huge_idle"),
                    limit_left(&mut undone),
                );
                if report.huge == Step::Done {
                    report.idle = Some(Step::of(
                        write(&format!("{ZRAM}/writeback"), "idle"),
                        limit_left(&mut undone),
                    ));
                }
            }
        } else {
            report.huge = Step::NotTried;
        }
        write_noting(&format!("{ZRAM}/writeback_limit"), "0", &mut undone);
        write_noting(&format!("{ZRAM}/compact"), "1", &mut undone);
        write_noting(REREPORT, "1", &mut undone);
        let after = zram_stat(&mut undone);
        report.store_after_kb = after.mem_used_kb;
        report.written_pages = backing_stat(&mut undone)
            .written_kb
            .saturating_sub(backing_before.written_kb)
            / 4;
        let device = match read(&format!("{ZRAM}/backing_dev")) {
            Ok(device) => device,
            Err(why) => {
                undone.push(why);
                String::new()
            }
        };
        let name = device.trim().rsplit('/').next().unwrap_or("").to_string();
        report.reads = match read("/proc/diskstats") {
            Ok(text) => disk_reads(&text, &name),
            Err(why) => {
                undone.push(why);
                None
            }
        };
        report.took = began.elapsed();
        report.undone = undone;
        say(&report.line());
        0
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub use system::{run, setup};
