//! What the guest kernel's own memory is made of: `dsa-channeld --memory-report`.
//!
//! The guest's memory report to the host gives the kernel's costs as sums (unreclaimable slab,
//! kernel stacks, page tables, vmalloc). Which slab caches, which vmalloc users and which
//! threads make them up can only be read as root: `/proc/slabinfo` and `/proc/vmallocinfo`
//! are root's alone, and the shell of a user build is not root. init runs this as root, in a
//! domain of its own that may only read, when developer mode is on and the shell asks for it
//! (`setprop debug.dsa.memory_report 1`, `dsa-channeld.rc`). It writes the report to the kernel
//! log, one record per line, each starting with [`MARK`], between a `begin` and an `end` line,
//! where `logcat -b kernel` shows it. Every slab cache gets a line, with its slab size and
//! whether the kernel counts it as reclaimable (`/sys/kernel/slab/<cache>/reclaim_account`), so
//! SUnreclaim can be read cache by cache.
//!
//! The report names caches, functions and process names, never an address: a vmalloc area's
//! address would tell where the kernel lies in memory.
//!
//! The host's diagnostics (`dsa memory snapshot`, `dsa logs collect`) carry a report too,
//! without developer mode: the control daemon sets [`SNAPSHOT_PROPERTY`] as the collection
//! starts, init runs the report, and once the rest has been gathered the daemon takes the last
//! whole report out of the kernel's log buffer ([`last_report`]) as
//! `android/kernel-memory-report.txt`. The collection also carries `/proc/vmstat` twice,
//! [`VMSTAT_INTERVAL`] apart ([`vmstat_files`]), so the page cache's churn between the two can
//! be read, and the report lists what the processes that read and write the most did
//! (`/proc/<pid>/io`, which only root may read for another user's process).
//!
//! It also names the files the page cache holds, as far as processes map them: each process's
//! `/proc/<pid>/smaps` gives its share of every mapped file, and the shares summed over all
//! processes are the file's mapped pages ([`crate::smaps`]). Files on the disks the guest maps
//! in place (DAX) are listed apart: their pages are the host's, not the page cache's. What the
//! page cache holds of files nobody maps (read, not mapped) the kernel names no file for, so
//! the report asks every file ([`crate::page_cache_files`]): it runs `dsa-channeld
//! --page-cache-files`, which opens each file and asks the kernel what of it is cached, and lists
//! the files and their owners by what they hold beyond the processes' mappings, and each loop
//! device with what its backing file holds.

use std::collections::HashMap;
use std::time::Duration;

use crate::smaps::{cached_files, mounts, Mapping};

/// What starts every line of the report in the kernel log, after the daemon's own prefix.
pub const MARK: &str = "memory report: ";

/// The property the shell sets to ask for a report.
pub const PROPERTY: &str = "debug.dsa.memory_report";

/// The property the control daemon sets to ask for a report for the host's diagnostics, in
/// developer mode or not (`dsa-channeld.rc`). Its value is the time it was set, in seconds
/// since 1970, so each request changes it.
pub const SNAPSHOT_PROPERTY: &str = "vendor.dsa.memory.report";

/// How far apart the two copies of `/proc/vmstat` in the diagnostics are taken.
pub const VMSTAT_INTERVAL: Duration = Duration::from_secs(10);

/// The archive names of the two copies of `/proc/vmstat`.
pub const VMSTAT_FILES: [&str; 2] = ["android/proc-vmstat-0s.txt", "android/proc-vmstat-10s.txt"];

/// The archive name of the kernel memory report the diagnostics carry.
pub const REPORT_FILE: &str = "android/kernel-memory-report.txt";

/// How many processes the report lists by what they read and wrote.
pub const IO_LINES: usize = 25;

/// The size of each thread's kernel stack, in KiB, on both architectures the guest runs on.
pub const KERNEL_STACK_KIB: u64 = 16;

/// How many of the largest of each kind the report lists. Every slab cache is listed (a guest
/// has about 200), so the unreclaimable slab can be summed cache by cache.
pub const VMALLOC_LINES: usize = 30;
pub const THREAD_LINES: usize = 40;
pub const PAGE_TABLE_LINES: usize = 15;
pub const ALLOCATION_LINES: usize = 40;
pub const PAGE_CACHE_FILE_LINES: usize = 40;
pub const DAX_FILE_LINES: usize = 15;

/// The `/proc/meminfo` lines the report repeats, so its parts can be read against them.
pub const MEMINFO_KEYS: [&str; 11] = [
    "MemTotal",
    "MemFree",
    "Slab",
    "SReclaimable",
    "SUnreclaim",
    "KernelStack",
    "PageTables",
    "SecPageTables",
    "VmallocUsed",
    "Percpu",
    "Shmem",
];

/// One slab cache, as `/proc/slabinfo` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlabCache {
    pub name: String,
    pub active_objects: u64,
    pub objects: u64,
    pub object_size: u64,
    /// How many objects one slab holds, and how many 4 KiB pages it takes (the slab's order
    /// as a page count). A slab is freed only once all its objects are, so the more objects a
    /// slab holds, the more partly used slabs a cache keeps.
    pub objects_per_slab: u64,
    pub pages_per_slab: u64,
    /// The memory its slabs take, in KiB.
    pub kib: u64,
}

impl SlabCache {
    /// What its slabs hold beyond the objects in use, in KiB: free objects and the slack of
    /// each slab.
    pub fn unused_kib(&self) -> u64 {
        self.kib
            .saturating_sub(self.active_objects * self.object_size / 1024)
    }
}

/// The caches of a `/proc/slabinfo` (version 2.1), largest first. A line that does not parse
/// is skipped.
pub fn slab_caches(slabinfo: &str) -> Vec<SlabCache> {
    let mut caches: Vec<SlabCache> = slabinfo
        .lines()
        .filter(|line| !line.starts_with("slabinfo") && !line.starts_with('#'))
        .filter_map(|line| {
            // name active_objs num_objs objsize objperslab pagesperslab : tunables ... :
            // slabdata active_slabs num_slabs sharedavail
            let (head, rest) = line.split_once(':')?;
            let mut fields = head.split_whitespace();
            let name = fields.next()?.to_string();
            let numbers: Vec<u64> = fields.map(|f| f.parse().ok()).collect::<Option<_>>()?;
            let [active_objects, objects, object_size, objects_per_slab, pages_per_slab] =
                numbers[..]
            else {
                return None;
            };
            let slabdata = rest.split_once("slabdata")?.1;
            let num_slabs: u64 = slabdata.split_whitespace().nth(1)?.parse().ok()?;
            Some(SlabCache {
                name,
                active_objects,
                objects,
                object_size,
                objects_per_slab,
                pages_per_slab,
                kib: num_slabs * pages_per_slab * 4,
            })
        })
        .collect();
    caches.sort_by(|a, b| b.kib.cmp(&a.kib).then_with(|| a.name.cmp(&b.name)));
    caches
}

/// The memory one function's vmalloc areas hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmallocUser {
    /// The function that asked for them, without its offset.
    pub caller: String,
    pub kib: u64,
    pub areas: u64,
}

/// The users of a `/proc/vmallocinfo`, largest first, by the pages each area holds. Areas
/// with no pages of their own (an `ioremap` of a device, a `vmap` of pages counted elsewhere)
/// are left out, as the kernel's `VmallocUsed` leaves them out.
pub fn vmalloc_users(vmallocinfo: &str) -> Vec<VmallocUser> {
    let mut users: Vec<VmallocUser> = Vec::new();
    for line in vmallocinfo.lines() {
        let mut fields = line.split_whitespace();
        // The address range, then the size; neither goes into the report.
        if fields.next().is_none() || fields.next().is_none() {
            continue;
        }
        let rest: Vec<&str> = fields.collect();
        let Some(pages) = rest
            .iter()
            .find_map(|f| f.strip_prefix("pages="))
            .and_then(|n| n.parse::<u64>().ok())
        else {
            continue;
        };
        let caller = rest
            .first()
            .filter(|f| !f.contains('='))
            .map_or("unknown", |f| f.split('+').next().unwrap_or(f));
        let caller = if caller.is_empty() { "unknown" } else { caller };
        match users.iter_mut().find(|u| u.caller == caller) {
            Some(user) => {
                user.kib += pages * 4;
                user.areas += 1;
            }
            None => users.push(VmallocUser {
                caller: caller.to_string(),
                kib: pages * 4,
                areas: 1,
            }),
        }
    }
    users.sort_by(|a, b| b.kib.cmp(&a.kib).then_with(|| a.caller.cmp(&b.caller)));
    users
}

/// One allocation site of the kernel, as memory allocation profiling (`/proc/allocinfo`)
/// counts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllocationSite {
    /// The source file and line, such as `mm/slub.c:2462`.
    pub site: String,
    /// The function the allocation is made in.
    pub function: String,
    pub kib: u64,
    /// How many allocations made there are still held.
    pub calls: u64,
}

/// The allocation sites of a `/proc/allocinfo` that hold memory now, largest first. Only a
/// kernel built with memory allocation profiling has the file; it lists every page and slab
/// allocation by the place in the source that made it, including the memory `/proc/meminfo`
/// gives no line of its own (drivers, DMA buffers, page structs of added memory).
pub fn allocation_sites(allocinfo: &str) -> Vec<AllocationSite> {
    let mut sites: Vec<AllocationSite> = allocinfo
        .lines()
        .filter(|line| !line.starts_with("allocinfo") && !line.trim_start().starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let bytes: u64 = fields.next()?.parse().ok()?;
            let calls: u64 = fields.next()?.parse().ok()?;
            let site = fields.next()?.to_string();
            let function = fields
                .find_map(|f| f.strip_prefix("func:"))
                .unwrap_or("unknown")
                .to_string();
            (bytes > 0).then_some(AllocationSite {
                site,
                function,
                kib: bytes / 1024,
                calls,
            })
        })
        .collect();
    sites.sort_by(|a, b| b.kib.cmp(&a.kib).then_with(|| a.site.cmp(&b.site)));
    sites
}

/// One process as its `/proc/<pid>/status` and command line describe it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub name: String,
    pub threads: u64,
    /// A kernel thread: a child of `kthreadd`, or `kthreadd` itself.
    pub kernel: bool,
    /// Its page tables, in KiB (`VmPTE`); 0 for a kernel thread.
    pub page_tables_kib: u64,
    /// What it read and wrote since it started (`/proc/<pid>/io`); `None` when that could not
    /// be read.
    pub io: Option<ProcessIo>,
}

/// What a process read and wrote since it started, in bytes, as `/proc/<pid>/io` counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProcessIo {
    /// Read through any system call, from the page cache or not (`rchar`).
    pub read_chars: u64,
    /// Written through any system call (`wchar`).
    pub written_chars: u64,
    /// Read from a block device: what the page cache did not hold (`read_bytes`).
    pub read_bytes: u64,
    /// Sent to a block device, or to be (`write_bytes`).
    pub write_bytes: u64,
    /// Written to the page cache and dropped before it reached the device
    /// (`cancelled_write_bytes`).
    pub cancelled_write_bytes: u64,
}

/// The counts of one `/proc/<pid>/io`. `None` when it has none of them.
pub fn process_io(io: &str) -> Option<ProcessIo> {
    let field = |key: &str| {
        io.lines().find_map(|line| {
            line.strip_prefix(key)?
                .strip_prefix(':')?
                .trim()
                .parse::<u64>()
                .ok()
        })
    };
    let read_chars = field("rchar");
    let read_bytes = field("read_bytes");
    if read_chars.is_none() && read_bytes.is_none() {
        return None;
    }
    Some(ProcessIo {
        read_chars: read_chars.unwrap_or(0),
        written_chars: field("wchar").unwrap_or(0),
        read_bytes: read_bytes.unwrap_or(0),
        write_bytes: field("write_bytes").unwrap_or(0),
        cancelled_write_bytes: field("cancelled_write_bytes").unwrap_or(0),
    })
}

/// The two copies of `/proc/vmstat` the diagnostics carry: one now, one [`VMSTAT_INTERVAL`]
/// later (`wait` waits that long), each named as [`VMSTAT_FILES`] says, with its content or why
/// it could not be read.
pub fn vmstat_files(
    read: &dyn Fn() -> Result<Vec<u8>, String>,
    wait: &dyn Fn(Duration),
) -> Vec<(String, Result<Vec<u8>, String>)> {
    let first = read();
    wait(VMSTAT_INTERVAL);
    let second = read();
    vec![
        (VMSTAT_FILES[0].to_string(), first),
        (VMSTAT_FILES[1].to_string(), second),
    ]
}

/// The last whole report in `log`, the kernel log's records as text, oldest first: the lines
/// from its `begin` to its `end`, each without what comes before [`MARK`], one to a line.
/// `None` when no report has both.
pub fn last_report(log: &[String]) -> Option<String> {
    let lines: Vec<&str> = log
        .iter()
        .filter_map(|record| {
            let at = record.find(MARK)?;
            Some(record[at + MARK.len()..].trim_end())
        })
        .collect();
    let end = lines.iter().rposition(|line| *line == "end")?;
    let begin = lines[..end].iter().rposition(|line| *line == "begin")?;
    let mut text = String::new();
    for line in &lines[begin..=end] {
        text.push_str(line);
        text.push('\n');
    }
    Some(text)
}

/// The process of one `/proc/<pid>/status`, named by the first word of its command line when
/// it has one (the status gives only the first 15 characters). `None` when the status does
/// not parse.
pub fn process(pid: u32, status: &str, cmdline: &[u8]) -> Option<Process> {
    let field = |key: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))
            .map(str::trim)
    };
    let short = field("Name")?;
    let threads = field("Threads")?.parse().ok()?;
    let parent: u32 = field("PPid")?.parse().ok()?;
    let page_tables_kib = field("VmPTE")
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .unwrap_or(0);
    let kernel = pid == 2 || parent == 2;
    let long = cmdline
        .split(|b| *b == 0)
        .next()
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .unwrap_or_default();
    // A command line's first word is a path for a native program, a package name for an app.
    let long = long.rsplit('/').next().unwrap_or(&long).to_string();
    let name = if kernel || long.is_empty() {
        short.to_string()
    } else {
        long
    };
    Some(Process {
        pid,
        name: name.split_whitespace().collect::<Vec<_>>().join("_"),
        threads,
        kernel,
        page_tables_kib,
        io: None,
    })
}

/// The name kernel threads of one kind share: the part before any `/` (`kworker/u8:3-events`,
/// `kdmflush/253:4`), without a trailing number (`loop12`). A name with a `/` keeps its head
/// whole, because there the digits belong to the name (`jbd2/dm-12-8`).
pub fn kernel_thread_kind(name: &str) -> String {
    let head = name.split('/').next().unwrap_or(name);
    if head.len() != name.len() {
        return head.to_string();
    }
    let kind = head.trim_end_matches(|c: char| c.is_ascii_digit());
    let kind = if kind.is_empty() { head } else { kind };
    kind.to_string()
}

/// Threads of one kind: kernel threads by [`kernel_thread_kind`], user threads by process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadGroup {
    pub name: String,
    pub kernel: bool,
    pub threads: u64,
    pub processes: u64,
}

/// The threads of `processes` in groups, most threads first.
pub fn thread_groups(processes: &[Process]) -> Vec<ThreadGroup> {
    let mut groups: Vec<ThreadGroup> = Vec::new();
    for p in processes {
        let name = if p.kernel {
            kernel_thread_kind(&p.name)
        } else {
            p.name.clone()
        };
        match groups
            .iter_mut()
            .find(|g| g.kernel == p.kernel && g.name == name)
        {
            Some(group) => {
                group.threads += p.threads;
                group.processes += 1;
            }
            None => groups.push(ThreadGroup {
                name,
                kernel: p.kernel,
                threads: p.threads,
                processes: 1,
            }),
        }
    }
    groups.sort_by(|a, b| b.threads.cmp(&a.threads).then_with(|| a.name.cmp(&b.name)));
    groups
}

/// The report's lines about what `processes` read and wrote: the total, then the
/// [`IO_LINES`] that read the most from devices, ties broken by what they read through any
/// call. One line saying it is missing when no process's counts could be read.
pub fn io_lines(processes: &[Process]) -> Vec<String> {
    let mut with_io: Vec<(&Process, ProcessIo)> = processes
        .iter()
        .filter_map(|p| p.io.map(|io| (p, io)))
        .collect();
    if with_io.is_empty() {
        return vec!["missing io /proc/<pid>/io could not be read for any process".into()];
    }
    let read: u64 = with_io.iter().map(|(_, io)| io.read_bytes).sum();
    let written: u64 = with_io.iter().map(|(_, io)| io.write_bytes).sum();
    let mut lines = vec![format!("io-total {} {read} {written}", with_io.len())];
    with_io.sort_by(|(a, x), (b, y)| {
        y.read_bytes
            .cmp(&x.read_bytes)
            .then(y.read_chars.cmp(&x.read_chars))
            .then(a.pid.cmp(&b.pid))
    });
    for (p, io) in with_io.iter().take(IO_LINES) {
        lines.push(format!(
            "io {} {} {} {} {} {} {}",
            p.name,
            p.pid,
            io.read_chars,
            io.written_chars,
            io.read_bytes,
            io.write_bytes,
            io.cancelled_write_bytes
        ));
    }
    lines
}

/// The value of `key` in a `/proc/meminfo`, in KiB.
pub fn meminfo_kib(meminfo: &str, key: &str) -> Option<u64> {
    meminfo.lines().find_map(|line| {
        let value = line.strip_prefix(key)?.strip_prefix(':')?;
        value.split_whitespace().next()?.parse().ok()
    })
}

/// The value of `key` in a cgroup's `cgroup.stat`.
pub fn cgroup_stat(stat: &str, key: &str) -> Option<u64> {
    stat.lines().find_map(|line| {
        let (name, value) = line.split_once(' ')?;
        (name == key).then(|| value.trim().parse().ok())?
    })
}

/// What the report is made from. A file the guest could not read is `None`, and the report
/// says so in its place.
#[derive(Debug, Default, Clone)]
pub struct Sources {
    pub meminfo: Option<String>,
    pub slabinfo: Option<String>,
    pub vmallocinfo: Option<String>,
    pub processes: Vec<Process>,
    /// The root cgroup's `cgroup.stat`: live and dying descendants.
    pub cgroup_stat: Option<String>,
    /// dm-bufio's `current_allocated_bytes`: the dm-verity hash blocks it caches.
    pub bufio_bytes: Option<String>,
    /// `/proc/allocinfo`, which only a kernel built with memory allocation profiling has.
    pub allocinfo: Option<String>,
    /// Whether each slab cache's memory is counted as reclaimable (SReclaimable) or not
    /// (SUnreclaim), by name, from `/sys/kernel/slab/<cache>/reclaim_account`. A cache missing
    /// here is reported as unknown.
    pub slab_reclaim: Vec<(String, bool)>,
    /// The file mappings of each process whose `/proc/<pid>/smaps` could be read, for which
    /// files the mapped page cache holds ([`crate::smaps`]).
    pub file_mappings: Vec<Vec<Mapping>>,
    /// `/proc/self/mountinfo`, which says which of those files are on a disk the guest maps in
    /// place (DAX) and so not in the page cache.
    pub mounts: Option<String>,
    /// The page cache walk's records ([`crate::page_cache_files::encode`]), or why it could not
    /// run. `None` when it was not asked for.
    pub page_cache_walk: Option<Result<String, String>>,
    /// The guest's persistent memory disks (`pmem0`, `pmem1`, ...), each with what its `ro`
    /// flag in [`BLOCK_SYSFS`] read, or why it could not be read. The host maps those disks
    /// read only, and the guest's kernel marks them so; the shell may not read the flag.
    pub persistent_memory_disks: Vec<(String, Result<String, String>)>,
}

/// Where the kernel lists its block devices, one link for each.
pub const BLOCK_SYSFS: &str = "/sys/block";

/// How many persistent memory disks the report looks for: `pmem0` up to this, less one. The
/// host attaches the system disk and the add-on disk, and each add-on image in its
/// direct-mapped mode.
pub const PERSISTENT_MEMORY_DISKS: usize = 16;

/// The report's line for one persistent memory disk: `block-read-only <name> 0|1`, or
/// `missing block-read-only <name> <why>` when its flag could not be read or is neither.
pub fn persistent_memory_line(name: &str, flag: &Result<String, String>) -> String {
    match flag.as_deref().map(str::trim) {
        Ok(value @ ("0" | "1")) => format!("block-read-only {name} {value}"),
        Ok(other) => format!("missing block-read-only {name} its ro flag reads {other:?}"),
        Err(why) => format!("missing block-read-only {name} {why}"),
    }
}

/// Where the kernel lists its slab caches, one directory (or, for a merged cache, a link to
/// its group's directory) for each.
pub const SLAB_SYSFS: &str = "/sys/kernel/slab";

/// The path of a slab cache's reclaim flag, or `None` for a name that is not one directory
/// entry (it could not name a cache's own entry in [`SLAB_SYSFS`]).
pub fn slab_reclaim_path(cache: &str) -> Option<String> {
    (!cache.is_empty() && !cache.contains('/') && cache != "." && cache != "..")
        .then(|| format!("{SLAB_SYSFS}/{cache}/reclaim_account"))
}

/// The report's lines, without [`MARK`]: `begin`, then each part, then `end`. Each line is
/// words separated by spaces, its kind first:
///
/// - `meminfo <key> <KiB>`
/// - `slab-total <caches> <KiB> <unused KiB>`, then `slab-unreclaimable <caches> <KiB> <unused
///   KiB>` for the caches counted in SUnreclaim, then for every cache
///   `slab <name> <KiB> <active> <objects> <size> <objects per slab> <pages per slab>
///   reclaimable|unreclaimable|unknown`
/// - `vmalloc-total <areas> <KiB>`, then `vmalloc <caller> <KiB> <areas>`
/// - `threads-total <threads> <kernel threads> <user threads> <stack KiB each>`, then
///   `threads kernel|user <name> <threads> <processes>`
/// - `page-tables <process> <KiB>`
/// - `io-total <processes> <bytes read from devices> <bytes written to devices>`, then
///   `io <process> <pid> <rchar> <wchar> <read_bytes> <write_bytes> <cancelled_write_bytes>`
///   for the processes that read the most from devices (what the page cache did not hold),
///   then the most through any call
/// - `cgroups <descendants> <dying>`
/// - `bufio <bytes>`
/// - `allocinfo-total <sites> <KiB>`, then `allocinfo <file:line> <function> <KiB> <calls>`
/// - `mapped-files <processes> <page cache KiB> <DAX KiB>`: what the processes' file mappings
///   hold, summed over the processes with a file mapping; `page-cache-unmapped <KiB>`, the page
///   cache beyond shared memory and those mappings (files read, not mapped); then
///   `page-cache-file <KiB> <path>` for the files of the page cache the processes map the most
///   of, and `dax-file <KiB> <path>` for those on a disk the guest maps in place, which are the
///   host's pages and not in the page cache. A path is the line's last field and may hold
///   spaces.
/// - the page cache file by file, mapped or not, grouped by mount and owner, and the loop
///   devices, when the walk ran ([`crate::page_cache_files::report_lines`])
/// - `block-read-only <disk> 0|1` for each persistent memory disk, 1 when the guest's kernel
///   keeps it read only
/// - `missing <what> <why>` for a part that could not be read
pub fn report(sources: &Sources) -> Vec<String> {
    let mut lines = vec!["begin".to_string()];
    match &sources.meminfo {
        Some(meminfo) => {
            for key in MEMINFO_KEYS {
                if let Some(kib) = meminfo_kib(meminfo, key) {
                    lines.push(format!("meminfo {key} {kib}"));
                }
            }
        }
        None => lines.push("missing meminfo /proc/meminfo could not be read".into()),
    }
    match &sources.slabinfo {
        Some(slabinfo) => {
            let caches = slab_caches(slabinfo);
            let total: u64 = caches.iter().map(|c| c.kib).sum();
            let unused: u64 = caches.iter().map(SlabCache::unused_kib).sum();
            lines.push(format!("slab-total {} {total} {unused}", caches.len()));
            let reclaim = |name: &str| {
                sources
                    .slab_reclaim
                    .iter()
                    .find(|(cache, _)| cache == name)
                    .map(|(_, reclaimable)| *reclaimable)
            };
            let unreclaimable: Vec<&SlabCache> = caches
                .iter()
                .filter(|c| reclaim(&c.name) == Some(false))
                .collect();
            if caches.iter().any(|c| reclaim(&c.name).is_some()) {
                lines.push(format!(
                    "slab-unreclaimable {} {} {}",
                    unreclaimable.len(),
                    unreclaimable.iter().map(|c| c.kib).sum::<u64>(),
                    unreclaimable.iter().map(|c| c.unused_kib()).sum::<u64>()
                ));
            } else {
                lines.push(
                    "missing slab-reclaim /sys/kernel/slab/<cache>/reclaim_account could not be \
                     read"
                        .into(),
                );
            }
            for c in &caches {
                let class = match reclaim(&c.name) {
                    Some(true) => "reclaimable",
                    Some(false) => "unreclaimable",
                    None => "unknown",
                };
                lines.push(format!(
                    "slab {} {} {} {} {} {} {} {class}",
                    c.name,
                    c.kib,
                    c.active_objects,
                    c.objects,
                    c.object_size,
                    c.objects_per_slab,
                    c.pages_per_slab
                ));
            }
        }
        None => lines.push(
            "missing slab /proc/slabinfo could not be read (a kernel without SLUB_DEBUG has none)"
                .into(),
        ),
    }
    match &sources.vmallocinfo {
        Some(vmallocinfo) => {
            let users = vmalloc_users(vmallocinfo);
            let total: u64 = users.iter().map(|u| u.kib).sum();
            let areas: u64 = users.iter().map(|u| u.areas).sum();
            lines.push(format!("vmalloc-total {areas} {total}"));
            for u in users.iter().take(VMALLOC_LINES) {
                lines.push(format!("vmalloc {} {} {}", u.caller, u.kib, u.areas));
            }
        }
        None => lines.push("missing vmalloc /proc/vmallocinfo could not be read".into()),
    }
    if sources.processes.is_empty() {
        lines.push("missing threads no process could be read in /proc".into());
    } else {
        let kernel: u64 = sources
            .processes
            .iter()
            .filter(|p| p.kernel)
            .map(|p| p.threads)
            .sum();
        let user: u64 = sources
            .processes
            .iter()
            .filter(|p| !p.kernel)
            .map(|p| p.threads)
            .sum();
        lines.push(format!(
            "threads-total {} {kernel} {user} {KERNEL_STACK_KIB}",
            kernel + user
        ));
        let groups = thread_groups(&sources.processes);
        for kind in [true, false] {
            for g in groups
                .iter()
                .filter(|g| g.kernel == kind)
                .take(THREAD_LINES)
            {
                lines.push(format!(
                    "threads {} {} {} {}",
                    if kind { "kernel" } else { "user" },
                    g.name,
                    g.threads,
                    g.processes
                ));
            }
        }
        let mut by_tables: Vec<&Process> = sources
            .processes
            .iter()
            .filter(|p| p.page_tables_kib > 0)
            .collect();
        by_tables.sort_by_key(|p| std::cmp::Reverse(p.page_tables_kib));
        for p in by_tables.iter().take(PAGE_TABLE_LINES) {
            lines.push(format!("page-tables {} {}", p.name, p.page_tables_kib));
        }
        lines.extend(io_lines(&sources.processes));
    }
    match sources.cgroup_stat.as_deref().map(|stat| {
        (
            cgroup_stat(stat, "nr_descendants"),
            cgroup_stat(stat, "nr_dying_descendants"),
        )
    }) {
        Some((Some(live), Some(dying))) => lines.push(format!("cgroups {live} {dying}")),
        _ => lines.push("missing cgroups /sys/fs/cgroup/cgroup.stat could not be read".into()),
    }
    match sources
        .bufio_bytes
        .as_deref()
        .and_then(|b| b.trim().parse::<u64>().ok())
    {
        Some(bytes) => lines.push(format!("bufio {bytes}")),
        None => {
            lines.push("missing bufio dm-bufio's current_allocated_bytes could not be read".into())
        }
    }
    match &sources.allocinfo {
        Some(allocinfo) => {
            let sites = allocation_sites(allocinfo);
            let total: u64 = sites.iter().map(|s| s.kib).sum();
            lines.push(format!("allocinfo-total {} {total}", sites.len()));
            for s in sites.iter().take(ALLOCATION_LINES) {
                lines.push(format!(
                    "allocinfo {} {} {} {}",
                    s.site, s.function, s.kib, s.calls
                ));
            }
        }
        None => lines.push(
            "missing allocinfo /proc/allocinfo could not be read (only a kernel built with \
             build.sh --memory-profile has it)"
                .into(),
        ),
    }
    lines.extend(mapped_file_lines(sources));
    match &sources.page_cache_walk {
        Some(Ok(records)) => {
            let (mapped, unmapped) = mapped_page_cache(sources);
            lines.extend(crate::page_cache_files::report_lines(
                &crate::page_cache_files::parse(records),
                &mapped,
                unmapped,
                sources.mounts.as_deref().unwrap_or(""),
            ));
        }
        Some(Err(why)) => lines.push(format!("missing page-cache-walk {why}")),
        None => {}
    }
    for (name, flag) in &sources.persistent_memory_disks {
        lines.push(persistent_memory_line(name, flag));
    }
    lines.push("end".into());
    lines
}

/// What the processes map of each file of the page cache, in KiB by path, and the page cache
/// beyond shared memory and those mappings (`page-cache-unmapped`), when `/proc/meminfo` was
/// read.
fn mapped_page_cache(sources: &Sources) -> (HashMap<String, u64>, Option<u64>) {
    let mounts = mounts(sources.mounts.as_deref().unwrap_or(""));
    let read = sources
        .file_mappings
        .iter()
        .filter(|m| !m.is_empty())
        .map(Vec::as_slice);
    let (cached, _) = cached_files(read, &mounts);
    let mapped_kib: u64 = cached.iter().map(|f| f.kib).sum();
    let unmapped = sources.meminfo.as_deref().and_then(|meminfo| {
        let page_cache = meminfo_kib(meminfo, "Cached")?;
        let shmem = meminfo_kib(meminfo, "Shmem").unwrap_or(0);
        Some(page_cache.saturating_sub(shmem).saturating_sub(mapped_kib))
    });
    let by_path = cached.into_iter().map(|f| (f.path, f.kib)).collect();
    (by_path, unmapped)
}

/// The report's lines about the files the processes map (see [`report`]).
fn mapped_file_lines(sources: &Sources) -> Vec<String> {
    let read: Vec<&[Mapping]> = sources
        .file_mappings
        .iter()
        .filter(|m| !m.is_empty())
        .map(Vec::as_slice)
        .collect();
    if read.is_empty() {
        return vec![
            "missing mapped-files no process's /proc/<pid>/smaps could be read".to_string(),
        ];
    }
    let mounts = mounts(sources.mounts.as_deref().unwrap_or(""));
    let processes = read.len();
    let (cached, dax) = cached_files(read, &mounts);
    let cached_kib: u64 = cached.iter().map(|f| f.kib).sum();
    let dax_kib: u64 = dax.iter().map(|f| f.kib).sum();
    let mut lines = vec![format!("mapped-files {processes} {cached_kib} {dax_kib}")];
    if let Some(meminfo) = &sources.meminfo {
        if let Some(page_cache) = meminfo_kib(meminfo, "Cached") {
            let shmem = meminfo_kib(meminfo, "Shmem").unwrap_or(0);
            lines.push(format!(
                "page-cache-unmapped {}",
                page_cache.saturating_sub(shmem).saturating_sub(cached_kib)
            ));
        }
    }
    for f in cached.iter().take(PAGE_CACHE_FILE_LINES) {
        lines.push(format!("page-cache-file {} {}", f.kib, f.path));
    }
    for f in dax.iter().take(DAX_FILE_LINES) {
        lines.push(format!("dax-file {} {}", f.kib, f.path));
    }
    lines
}

/// Reads what the report is made from on this guest.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn read_sources() -> Sources {
    let read = |path: &str| std::fs::read_to_string(path).ok();
    let mut processes = Vec::new();
    let mut file_mappings = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            let dir = entry.path();
            let Ok(status) = std::fs::read_to_string(dir.join("status")) else {
                continue;
            };
            let cmdline = std::fs::read(dir.join("cmdline")).unwrap_or_default();
            if let Some(mut p) = process(pid, &status, &cmdline) {
                // Root reads another user's counts with dac_read_search and sys_ptrace
                // (channeld.cil); a kernel thread has them too.
                p.io = std::fs::read_to_string(dir.join("io"))
                    .ok()
                    .as_deref()
                    .and_then(process_io);
                processes.push(p);
                // Read as /proc/<pid>/io is (the same ptrace read check); a kernel thread has
                // no mappings.
                if let Some(mappings) = crate::smaps::read_mappings(pid) {
                    file_mappings.push(mappings);
                }
            }
        }
    }
    let slabinfo = read("/proc/slabinfo");
    // Each cache's reclaim flag. A merged cache's name is a link to the directory its group
    // shares, and the group shares the flag too (caches merge only with the same flags).
    let slab_reclaim = slabinfo
        .as_deref()
        .map(slab_caches)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|cache| {
            let flag = read(slab_reclaim_path(&cache.name)?.as_str())?;
            Some((cache.name, flag.trim() == "1"))
        })
        .collect();
    Sources {
        meminfo: read("/proc/meminfo"),
        slabinfo,
        vmallocinfo: read("/proc/vmallocinfo"),
        processes,
        cgroup_stat: read("/sys/fs/cgroup/cgroup.stat"),
        bufio_bytes: read("/sys/module/dm_bufio/parameters/current_allocated_bytes"),
        allocinfo: read("/proc/allocinfo"),
        slab_reclaim,
        file_mappings,
        mounts: read("/proc/self/mountinfo"),
        page_cache_walk: Some(run_page_cache_walk()),
        persistent_memory_disks: read_persistent_memory_disks(),
    }
}

/// Each persistent memory disk the guest has and its read-only flag. A disk whose link is
/// missing is not there; one whose flag cannot be read is reported with why.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn read_persistent_memory_disks() -> Vec<(String, Result<String, String>)> {
    (0..PERSISTENT_MEMORY_DISKS)
        .map(|n| format!("pmem{n}"))
        .filter(|name| std::fs::symlink_metadata(format!("{BLOCK_SYSFS}/{name}")).is_ok())
        .map(|name| {
            let flag = std::fs::read_to_string(format!("{BLOCK_SYSFS}/{name}/ro"))
                .map_err(|e| format!("its ro flag could not be read: {e}"));
            (name, flag)
        })
        .collect()
}

/// Runs the page cache walk (`dsa-channeld --page-cache-files`, this same program, which the
/// policy starts in a domain of its own) and returns its records, or why it gave none.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn run_page_cache_walk() -> Result<String, String> {
    let output = std::process::Command::new(crate::page_cache_files::PROGRAM)
        .arg(crate::page_cache_files::MODE)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("could not be started: {e}"))?;
    if !output.status.success() {
        return Err(format!("ended with {}", output.status));
    }
    String::from_utf8(output.stdout).map_err(|_| "wrote what is not UTF-8".to_string())
}

/// Writes the report through `say`, one line each, and returns the exit status.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn run(say: &dyn Fn(&str)) -> i32 {
    for line in report(&read_sources()) {
        say(&format!("{MARK}{line}"));
    }
    0
}
