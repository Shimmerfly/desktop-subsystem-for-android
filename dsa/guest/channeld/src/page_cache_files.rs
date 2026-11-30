//! Which files the page cache holds, file by file, mapped or not: `dsa-channeld
//! --page-cache-files`, which the memory report runs and reads.
//!
//! The memory report names the files the processes map, from their smaps, but most of the page
//! cache is files nobody maps: on the owner's PC (1.0.1-dev.42) with FLO open, 254 of the 294
//! MiB of page cache beyond shared memory. The kernel keeps no list of them. What it does say,
//! for a file one can open, is how many of its pages are cached, dirty, and evicted lately
//! (`cachestat`, Linux 6.5): the walk opens every regular file of every file system whose pages
//! are the guest's (ext4, f2fs, erofs and FAT, not the disks mapped in place, not tmpfs, which is
//! shared memory, and not FUSE, whose files are the ones under `/data/media` again) and asks.
//!
//! `/proc/kpageflags` and `/proc/kpagecgroup` would not do: they give each page's flags and
//! memory cgroup, never its file. `mincore` gives a file's cached pages too, but only through a
//! mapping of the whole file and without what was evicted, so it is the fallback for a kernel
//! built without `cachestat`. Both answer only for a file the caller owns or could write, or a
//! caller with `CAP_FOWNER` (`mm/filemap.c`, `can_do_cachestat`), and the walk runs as root.
//!
//! It needs to open every file, which is why it is a mode of its own: the platform's policy
//! forbids every domain but a few of its own to open an app's private files, so the walk runs in
//! a domain the policy leaves permissive (`channeld.cil`), while the report itself keeps its
//! read-only one. It reads, and writes only its records to its standard output: one line each,
//! fields apart by tabs ([`encode`], [`parse`]).
//!
//! The report lines it adds group the files by mount and by owner ([`owner`]): an app's package
//! for its code, data and profiles, an APEX, the logs, the system server's files, zram's backing
//! file. Each loop device is listed with what its backing file holds, which is the page cache a
//! second copy takes when the device reads without direct I/O ([`crate::loop_devices`]).

use std::collections::HashMap;
use std::time::Duration;

use crate::loop_devices::LoopDevice;

/// The command line argument that runs the walk.
pub const MODE: &str = "--page-cache-files";

/// The program the report runs the walk with: the daemon itself, whose file the policy lets the
/// report start in the walk's domain.
pub const PROGRAM: &str = "/vendor/bin/dsa-channeld";

/// The file systems the walk opens files on: those whose file pages are the guest's page
/// cache.
pub const WALKED_TYPES: [&str; 5] = ["ext4", "f2fs", "erofs", "vfat", "exfat"];

/// How long the walk may take; it stops there and says so.
pub const WALK_BUDGET: Duration = Duration::from_secs(6);

/// The most files the walk opens.
pub const MAX_FILES: u64 = 400_000;

/// How many files the report lists by their unmapped cache, and by what was evicted of them.
pub const UNMAPPED_FILE_LINES: usize = 60;
pub const EVICTED_FILE_LINES: usize = 20;

/// How many groups of files (mount and owner) the report lists.
pub const GROUP_LINES: usize = 40;

/// A mount the walk visits: the file system on device `dev`, from the folder `root` of it, at
/// `mount_point`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkMount {
    pub dev: (u32, u32),
    pub root: String,
    pub mount_point: String,
    pub fstype: String,
}

/// The mounts of a `/proc/<pid>/mountinfo` to walk: those of [`WALKED_TYPES`] not mapped in
/// place (`dax`, `dax=always`), each file system once. A file system mounted from its own root
/// is walked from its shortest mount point (`/apex/com.android.art`, not
/// `/apex/com.android.art@1`); one mounted only from folders (bind mounts) from each folder no
/// other covers. Sorted by mount point.
pub fn walk_mounts(mountinfo: &str) -> Vec<WalkMount> {
    let mut all: Vec<WalkMount> = Vec::new();
    for line in mountinfo.lines() {
        let Some((head, tail)) = line.split_once(" - ") else {
            continue;
        };
        let head: Vec<&str> = head.split_whitespace().collect();
        let tail: Vec<&str> = tail.split_whitespace().collect();
        let (Some(dev), Some(root), Some(point), Some(options), Some(fstype)) = (
            head.get(2),
            head.get(3),
            head.get(4),
            head.get(5),
            tail.first(),
        ) else {
            continue;
        };
        if !WALKED_TYPES.contains(fstype) {
            continue;
        }
        let super_options = tail.get(2).copied().unwrap_or("");
        if options
            .split(',')
            .chain(super_options.split(','))
            .any(|o| o == "dax" || o == "dax=always")
        {
            continue;
        }
        let Some((major, minor)) = dev.split_once(':') else {
            continue;
        };
        let (Ok(major), Ok(minor)) = (major.parse(), minor.parse()) else {
            continue;
        };
        all.push(WalkMount {
            dev: (major, minor),
            root: crate::loop_devices::unescape(root),
            mount_point: crate::loop_devices::unescape(point),
            fstype: fstype.to_string(),
        });
    }
    let under = |path: &str, folder: &str| {
        folder == "/"
            || path == folder
            || path
                .strip_prefix(folder)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    let mut chosen: Vec<WalkMount> = Vec::new();
    // Shortest roots first, then shortest mount points, so the first mount kept for a file
    // system covers every later one it can.
    all.sort_by(|a, b| {
        (a.root.len(), a.mount_point.len(), &a.mount_point).cmp(&(
            b.root.len(),
            b.mount_point.len(),
            &b.mount_point,
        ))
    });
    for mount in all {
        let covered = chosen
            .iter()
            .any(|c| c.dev == mount.dev && under(&mount.root, &c.root));
        if !covered {
            chosen.push(mount);
        }
    }
    chosen.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
    chosen
}

/// What the page cache holds of one file, in KiB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCache {
    pub path: String,
    /// The mount point of the walk that found it.
    pub mount_point: String,
    pub cached_kib: u64,
    pub dirty_kib: u64,
    /// Pages of it evicted lately whose shadow the kernel still keeps: what reading the file
    /// again would count as read back (`workingset_refault_file`). `None` when the walk could
    /// not tell (the `mincore` fallback).
    pub evicted_kib: Option<u64>,
}

/// One loop device as the walk found it, with what the page cache holds of its backing file in
/// KiB: `None` when the file could not be opened (it was deleted, or it is on a file system the
/// walk does not open).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopCache {
    pub device: LoopDevice,
    pub backing_cached_kib: Option<u64>,
}

/// How the walk went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WalkStats {
    /// Regular files it found, once each by device and inode.
    pub files: u64,
    /// Those it could not open or ask (an app's credential-encrypted files before the user
    /// unlocks, a file gone meanwhile).
    pub not_read: u64,
    pub millis: u64,
    /// It stopped at [`WALK_BUDGET`] or [`MAX_FILES`].
    pub cut_short: bool,
    /// It asked with `mincore`, which does not say what was evicted.
    pub mincore: bool,
}

/// What a walk found: the files with any page cached or evicted, the loop devices, how it went,
/// and what it could not read at all.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Walk {
    pub files: Vec<FileCache>,
    pub loops: Vec<LoopCache>,
    pub stats: WalkStats,
    pub missing: Vec<String>,
}

/// A path as one field of a record: tabs and line breaks, which only a hostile file name holds,
/// become `?`.
fn field(text: &str) -> String {
    text.replace(['\t', '\n', '\r'], "?")
}

fn optional(value: Option<u64>) -> String {
    value.map_or_else(|| "-".to_string(), |v| v.to_string())
}

/// The walk's records, one line each, fields apart by tabs:
///
/// - `file <cached KiB> <dirty KiB> <evicted KiB or -> <mount point> <path>`
/// - `loop <name> <dio 1|0|-> <offset> <deleted 1|0> <backing cached KiB or -> <backing file>`
/// - `walk <files> <not read> <ms> <cut short 1|0> <mincore 1|0>`
/// - `missing <what and why>`
pub fn encode(walk: &Walk) -> String {
    let mut out = String::new();
    for f in &walk.files {
        out.push_str(&format!(
            "file\t{}\t{}\t{}\t{}\t{}\n",
            f.cached_kib,
            f.dirty_kib,
            optional(f.evicted_kib),
            field(&f.mount_point),
            field(&f.path)
        ));
    }
    for l in &walk.loops {
        let d = &l.device;
        out.push_str(&format!(
            "loop\t{}\t{}\t{}\t{}\t{}\t{}\n",
            field(&d.name),
            match d.direct_io {
                Some(true) => "1",
                Some(false) => "0",
                None => "-",
            },
            d.offset,
            u8::from(d.deleted),
            optional(l.backing_cached_kib),
            field(&d.backing_file)
        ));
    }
    let s = walk.stats;
    out.push_str(&format!(
        "walk\t{}\t{}\t{}\t{}\t{}\n",
        s.files,
        s.not_read,
        s.millis,
        u8::from(s.cut_short),
        u8::from(s.mincore)
    ));
    for m in &walk.missing {
        out.push_str(&format!("missing\t{}\n", field(m)));
    }
    out
}

/// The walk from its records ([`encode`]). A line that does not parse is skipped.
pub fn parse(records: &str) -> Walk {
    let mut walk = Walk::default();
    let number = |f: Option<&str>| f.and_then(|v| v.parse::<u64>().ok());
    for line in records.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        match fields.as_slice() {
            ["file", cached, dirty, evicted, mount, path] => {
                let (Some(cached), Some(dirty)) = (number(Some(cached)), number(Some(dirty)))
                else {
                    continue;
                };
                walk.files.push(FileCache {
                    path: path.to_string(),
                    mount_point: mount.to_string(),
                    cached_kib: cached,
                    dirty_kib: dirty,
                    evicted_kib: number(Some(evicted)),
                });
            }
            ["loop", name, dio, offset, deleted, cached, backing] => {
                walk.loops.push(LoopCache {
                    device: LoopDevice {
                        name: name.to_string(),
                        backing_file: backing.to_string(),
                        deleted: *deleted == "1",
                        offset: number(Some(offset)).unwrap_or(0),
                        direct_io: match *dio {
                            "1" => Some(true),
                            "0" => Some(false),
                            _ => None,
                        },
                    },
                    backing_cached_kib: number(Some(cached)),
                });
            }
            ["walk", files, not_read, millis, cut, mincore] => {
                walk.stats = WalkStats {
                    files: number(Some(files)).unwrap_or(0),
                    not_read: number(Some(not_read)).unwrap_or(0),
                    millis: number(Some(millis)).unwrap_or(0),
                    cut_short: *cut == "1",
                    mincore: *mincore == "1",
                };
            }
            ["missing", what] => walk.missing.push(what.to_string()),
            _ => {}
        }
    }
    walk
}

/// Who a file's page cache is for, by where the file is: `package <name>` for an app's code
/// (`/data/app`), private data (`/data/data`, `/data/user`, `/data/user_de`), files on the shared
/// storage (`/data/media/<user>/Android/...`) and profiles (`/data/misc/profiles`); `apex
/// <name>`; `apex images` (`/data/apex`); `zram backing file` (`/data/per_boot`); `logs`;
/// `system_server`; `dalvik-cache`; `shared storage`; `dsa`; `misc <folder>`; otherwise
/// `other /<top folder>`.
pub fn owner(path: &str) -> String {
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    // A package's folder in /data/app is `<package>-<suffix>`; a package name has no `-`.
    let package_folder = |folder: &str| {
        folder
            .split_once('-')
            .map_or(folder, |(name, _)| name)
            .to_string()
    };
    let package = |name: &str| format!("package {name}");
    match parts.as_slice() {
        ["data", "app", first, second, ..] if first.starts_with("~~") => {
            package(&package_folder(second))
        }
        ["data", "app", folder, _, ..] => package(&package_folder(folder)),
        ["data", "data", name, _, ..] => package(name),
        ["data", "user" | "user_de", _, name, _, ..] => package(name),
        ["data", "media", _, "Android", "data" | "media" | "obb", name, _, ..] => package(name),
        ["data", "media", ..] => "shared storage".to_string(),
        ["data", "misc", "profiles", "cur", _, name, ..] => package(name),
        ["data", "misc", "profiles", "ref", name, ..] => package(name),
        ["data", "misc", "logd" | "log", ..]
        | ["data", "system", "dropbox", ..]
        | ["data", "tombstones" | "anr", ..] => "logs".to_string(),
        ["data", "system" | "system_ce" | "system_de", ..] => "system_server".to_string(),
        ["data", "dalvik-cache", ..] => "dalvik-cache".to_string(),
        ["data", "apex", ..] => "apex images".to_string(),
        ["data", "per_boot", ..] => "zram backing file".to_string(),
        ["data", "vendor", "dsa", ..] => "dsa".to_string(),
        ["data", "misc", folder, _, ..] => format!("misc {folder}"),
        ["apex", name, _, ..] => format!("apex {}", name.split('@').next().unwrap_or(name)),
        [top, ..] if !top.is_empty() => format!("other /{top}"),
        _ => "other".to_string(),
    }
}

/// The report's lines for a walk, without the report's mark (see
/// [`crate::memory_report::report`]). `mapped` is what the processes map of each file of the
/// page cache, in KiB, by path; `unmapped_kib` the page cache beyond shared memory and those
/// mappings (`page-cache-unmapped`), when known. All sizes in KiB.
///
/// - `page-cache-walk <files with pages cached> <cached> <unmapped> <evicted> <files>
///   <not read> <ms>`, then ` cut-short` if the walk stopped early and ` mincore` if it could not
///   tell what was evicted
/// - `page-cache-not-walked <KiB>`: the unmapped page cache no file the walk opened holds: a
///   compressed file system's cache of compressed data (erofs), files deleted while open (a loop
///   device's backing file), FUSE's own copies, block devices' caches
/// - `page-cache-group <cached> <unmapped> <evicted> <files> <mount point> <owner>`, the largest
///   unmapped first
/// - `page-cache-unmapped-file <unmapped> <cached> <evicted> <path>`
/// - `page-cache-evicted-file <evicted> <cached> <path>`: the files the kernel evicted the most
///   of lately, which reading again counts as read back
/// - `loop <name> dio=on|off|unknown <backing cached or unknown> <cached on its mount>
///   <mount point or -> <backing file>[ (deleted)]`, then `loop-backing-cached <KiB> <devices>`:
///   what the loop devices' backing files hold while their file systems keep the same bytes
/// - `missing page-cache-walk <why>`
///
/// The owner and a path are the line's last field and may hold spaces.
pub fn report_lines(
    walk: &Walk,
    mapped: &HashMap<String, u64>,
    unmapped_kib: Option<u64>,
    mountinfo: &str,
) -> Vec<String> {
    let mut lines = Vec::new();
    for why in &walk.missing {
        lines.push(format!("missing page-cache-walk {why}"));
    }
    let unmapped_of = |f: &FileCache| {
        f.cached_kib
            .saturating_sub(mapped.get(&f.path).copied().unwrap_or(0))
    };
    let evicted = |f: &FileCache| f.evicted_kib.unwrap_or(0);
    let cached: u64 = walk.files.iter().map(|f| f.cached_kib).sum();
    let unmapped: u64 = walk.files.iter().map(unmapped_of).sum();
    let evicted_total: u64 = walk.files.iter().map(evicted).sum();
    let with_cache = walk.files.iter().filter(|f| f.cached_kib > 0).count();
    let s = walk.stats;
    let mut head = format!(
        "page-cache-walk {with_cache} {cached} {unmapped} {evicted_total} {} {} {}",
        s.files, s.not_read, s.millis
    );
    if s.cut_short {
        head.push_str(" cut-short");
    }
    if s.mincore {
        head.push_str(" mincore");
    }
    lines.push(head);
    if let Some(total) = unmapped_kib {
        lines.push(format!(
            "page-cache-not-walked {}",
            total.saturating_sub(unmapped)
        ));
    }

    // Groups by mount and owner.
    #[derive(Default)]
    struct Group {
        cached: u64,
        unmapped: u64,
        evicted: u64,
        files: u64,
    }
    let mut groups: HashMap<(String, String), Group> = HashMap::new();
    for f in &walk.files {
        let g = groups
            .entry((f.mount_point.clone(), owner(&f.path)))
            .or_default();
        g.cached += f.cached_kib;
        g.unmapped += unmapped_of(f);
        g.evicted += evicted(f);
        g.files += 1;
    }
    let mut groups: Vec<((String, String), Group)> = groups.into_iter().collect();
    groups.sort_by(|(ka, a), (kb, b)| {
        b.unmapped
            .cmp(&a.unmapped)
            .then(b.cached.cmp(&a.cached))
            .then(ka.cmp(kb))
    });
    for ((mount, who), g) in groups.iter().take(GROUP_LINES) {
        lines.push(format!(
            "page-cache-group {} {} {} {} {mount} {who}",
            g.cached, g.unmapped, g.evicted, g.files
        ));
    }

    let mut by_unmapped: Vec<&FileCache> =
        walk.files.iter().filter(|f| unmapped_of(f) > 0).collect();
    by_unmapped.sort_by(|a, b| {
        unmapped_of(b)
            .cmp(&unmapped_of(a))
            .then(a.path.cmp(&b.path))
    });
    for f in by_unmapped.iter().take(UNMAPPED_FILE_LINES) {
        lines.push(format!(
            "page-cache-unmapped-file {} {} {} {}",
            unmapped_of(f),
            f.cached_kib,
            evicted(f),
            f.path
        ));
    }
    let mut by_evicted: Vec<&FileCache> = walk.files.iter().filter(|f| evicted(f) > 0).collect();
    by_evicted.sort_by(|a, b| evicted(b).cmp(&evicted(a)).then(a.path.cmp(&b.path)));
    for f in by_evicted.iter().take(EVICTED_FILE_LINES) {
        lines.push(format!(
            "page-cache-evicted-file {} {} {}",
            evicted(f),
            f.cached_kib,
            f.path
        ));
    }

    // Each loop device: what its backing file holds, and what the files of the file system
    // mounted from it hold.
    let mut backing_total = 0;
    let mut backing_devices = 0;
    for l in &walk.loops {
        let d = &l.device;
        let source = format!("/dev/block/{}", d.name);
        let mount = mount_points_of(mountinfo, &source);
        let on_mount: u64 = walk
            .files
            .iter()
            .filter(|f| mount.contains(&f.mount_point))
            .map(|f| f.cached_kib)
            .sum();
        if let (Some(kib), false) = (l.backing_cached_kib, mount.is_empty()) {
            backing_total += kib;
            backing_devices += 1;
        }
        lines.push(format!(
            "loop {} dio={} {} {on_mount} {} {}{}",
            d.name,
            match d.direct_io {
                Some(true) => "on",
                Some(false) => "off",
                None => "unknown",
            },
            l.backing_cached_kib
                .map_or_else(|| "unknown".to_string(), |k| k.to_string()),
            mount.first().map_or("-", String::as_str),
            d.backing_file,
            if d.deleted { " (deleted)" } else { "" }
        ));
    }
    if !walk.loops.is_empty() {
        lines.push(format!(
            "loop-backing-cached {backing_total} {backing_devices}"
        ));
    }
    lines
}

/// The mount points `source` is mounted at in `mountinfo`, shortest first.
fn mount_points_of(mountinfo: &str, source: &str) -> Vec<String> {
    let mut points: Vec<String> = mountinfo
        .lines()
        .filter_map(|line| {
            let (head, tail) = line.split_once(" - ")?;
            let point = head.split_whitespace().nth(4)?;
            let from = tail.split_whitespace().nth(1)?;
            (from == source).then(|| crate::loop_devices::unescape(point))
        })
        .collect();
    points.sort_by(|a, b| a.len().cmp(&b.len()).then(a.cmp(b)));
    points.dedup();
    points
}

/// The page cache of one open file in KiB: (cached, dirty, recently evicted) by `cachestat`, or
/// (cached, 0, `None`) by `mincore` when the kernel has no `cachestat` (`ENOSYS`), which
/// `use_mincore` remembers. `None` when neither answers.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn file_cache(
    file: &std::fs::File,
    size: u64,
    page_kib: u64,
    use_mincore: &mut bool,
) -> Option<(u64, u64, Option<u64>)> {
    use std::os::fd::AsRawFd;
    #[repr(C)]
    struct CachestatRange {
        off: u64,
        len: u64,
    }
    #[repr(C)]
    #[derive(Default)]
    struct Cachestat {
        nr_cache: u64,
        nr_dirty: u64,
        nr_writeback: u64,
        nr_evicted: u64,
        nr_recently_evicted: u64,
    }
    // The same number on x86_64 and arm64 (the generic table).
    const SYS_CACHESTAT: libc::c_long = 451;
    if !*use_mincore {
        let range = CachestatRange { off: 0, len: 0 };
        let mut stat = Cachestat::default();
        // SAFETY: the kernel reads one range and writes one cachestat, both on this stack
        // frame, for a descriptor this function borrows.
        let done = unsafe {
            libc::syscall(
                SYS_CACHESTAT,
                file.as_raw_fd(),
                &range as *const CachestatRange,
                &mut stat as *mut Cachestat,
                0u32,
            )
        };
        if done == 0 {
            return Some((
                stat.nr_cache * page_kib,
                stat.nr_dirty * page_kib,
                Some(stat.nr_recently_evicted * page_kib),
            ));
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOSYS) {
            return None;
        }
        *use_mincore = true;
    }
    if size == 0 {
        return Some((0, 0, None));
    }
    let length = usize::try_from(size).ok()?;
    // SAFETY: a read-only shared mapping of a file this function borrows, unmapped below; no
    // page of it is touched, mincore only asks the kernel which are resident.
    unsafe {
        let address = libc::mmap(
            std::ptr::null_mut(),
            length,
            libc::PROT_READ,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        );
        if address == libc::MAP_FAILED {
            return None;
        }
        let page = (page_kib * 1024) as usize;
        let mut resident = vec![0u8; length.div_ceil(page)];
        let asked = libc::mincore(address, length, resident.as_mut_ptr());
        libc::munmap(address, length);
        if asked != 0 {
            return None;
        }
        let pages = resident.iter().filter(|b| **b & 1 == 1).count() as u64;
        Some((pages * page_kib, 0, None))
    }
}

/// Walks the mounts of [`walk_mounts`] and the loop devices, within [`WALK_BUDGET`] and
/// [`MAX_FILES`].
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn walk() -> Walk {
    use std::collections::HashSet;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::time::Instant;

    let started = Instant::now();
    let mut walk = Walk::default();
    let mountinfo = match std::fs::read_to_string("/proc/self/mountinfo") {
        Ok(text) => text,
        Err(error) => {
            walk.missing
                .push(format!("/proc/self/mountinfo could not be read: {error}"));
            return walk;
        }
    };
    // SAFETY: sysconf has no preconditions.
    let page_kib = (unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64) / 1024;
    let mut use_mincore = false;
    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    let open = |path: &std::path::Path| {
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
    };
    'mounts: for mount in walk_mounts(&mountinfo) {
        let top = std::path::PathBuf::from(&mount.mount_point);
        let Ok(top_meta) = std::fs::symlink_metadata(&top) else {
            continue;
        };
        let dev = top_meta.dev();
        let mut folders = vec![top];
        while let Some(folder) = folders.pop() {
            let Ok(entries) = std::fs::read_dir(&folder) else {
                continue;
            };
            for entry in entries.flatten() {
                if started.elapsed() >= WALK_BUDGET || walk.stats.files >= MAX_FILES {
                    walk.stats.cut_short = true;
                    break 'mounts;
                }
                let path = entry.path();
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                // Another file system mounted inside is walked as its own mount, or not at all.
                if meta.dev() != dev {
                    continue;
                }
                if meta.is_dir() {
                    folders.push(path);
                    continue;
                }
                if !meta.is_file() || !seen.insert((meta.dev(), meta.ino())) {
                    continue;
                }
                walk.stats.files += 1;
                let Some((cached, dirty, evicted)) = open(&path)
                    .ok()
                    .and_then(|file| file_cache(&file, meta.len(), page_kib, &mut use_mincore))
                else {
                    walk.stats.not_read += 1;
                    continue;
                };
                if cached > 0 || evicted.is_some_and(|e| e > 0) {
                    walk.files.push(FileCache {
                        path: path.to_string_lossy().into_owned(),
                        mount_point: mount.mount_point.clone(),
                        cached_kib: cached,
                        dirty_kib: dirty,
                        evicted_kib: evicted,
                    });
                }
            }
        }
    }
    // A file on a disk mapped in place keeps the disk's own entries where the page cache keeps
    // pages, and cachestat would read them as pages evicted: such a backing file holds no page
    // cache, and is not asked.
    let mounts = crate::smaps::mounts(&mountinfo);
    let device_of = |dev: u64| {
        let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
        let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
        (major as u32, minor as u32)
    };
    for device in crate::loop_devices::read() {
        let backing_cached_kib = if device.deleted {
            None
        } else {
            std::fs::symlink_metadata(&device.backing_file)
                .ok()
                .and_then(|meta| {
                    let dev = device_of(meta.dev());
                    if mounts.backing(dev, &device.backing_file) == crate::smaps::Backing::Dax {
                        return Some((0, 0, None));
                    }
                    let file = open(std::path::Path::new(&device.backing_file)).ok()?;
                    file_cache(&file, meta.len(), page_kib, &mut use_mincore)
                })
                .map(|(cached, _, _)| cached)
        };
        walk.loops.push(LoopCache {
            device,
            backing_cached_kib,
        });
    }
    walk.stats.mincore = use_mincore;
    walk.stats.millis = started.elapsed().as_millis() as u64;
    walk
}

/// Runs the walk and writes its records to standard output; returns the exit status.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn run() -> i32 {
    use std::io::Write;
    let records = encode(&walk());
    match std::io::stdout().lock().write_all(records.as_bytes()) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}
